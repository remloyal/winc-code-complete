# Winc Complete

Model-driven Fill-in-the-Middle (FIM) inline code completion for [Winc](https://github.com/DEEIX-AI/Winc) (`>= 0.4.0`).

[中文说明](./README.zh-CN.md)

> Development preview (`remloyal.winc-complete`, v0.0.20): FIM autocomplete + Continue-style Chat panel + built-in tool-calling Agent + optional external ACP agent backend, with Anthropic Claude support, auto context, custom slash commands, glob-scoped rules, history search, in-conversation message search, categorized in-page settings for all non-secret options, dynamic model list picker, connection testing, agent web fetch + task list + background terminal commands, delete/move/editor-command tools, multi-file `apply_patch`, semantic `search_codebase`, multimodal image input, chat-completions fallback, chat compaction + Markdown/JSON/HTML export, MCP tools and prompts (stdio, Streamable HTTP, legacy SSE; resources/prompts/OAuth), global always-allow tools, LSP-backed `@symbol:` resolution, line-range `@file:`, `@prompt:`, `@codebase`/`@terminal`/`@clipboard` context, `@` mention suggestions, per-reply token/cost/cache usage, context-window hints + history budget trimming, per-hunk undo/redo, multi-candidate completion cycling, Next Edit, slash `/help` palette, pins/branch/import history, formatting provider, and ACP terminal/modes/config options, terminal-based sign-in, session title sync, `+` ACP session menu, MCP forwarding and usage updates.

## Features

- Inline ghost-text suggestions via Winc's native `winc/setGhostText` (Tab accepts, Esc dismisses). Pressing `Ctrl+Space` also exposes up to 4 fetched candidates (starting with the active ghost suggestion) in Winc's completion list (`winc/completion`; automatic triggers return no items so the list never competes with ghost text).
- Providers: **DeepSeek** FIM (`api.deepseek.com/beta`, default `deepseek-flash`), **Codestral** (`api.mistral.ai/v1/fim/completions`, default `codestral-latest`), **Ollama** local (`/api/generate`, default `qwen2.5-coder:7b`), and **Custom** OpenAI-compatible `/completions` endpoints.
- FIM prompt templates adapted from Continue for custom endpoints: `qwen-coder`, `deepseek`, `codestral`, `starcoder`, `codellama`, `codegemma`, `granite4`, `seed-coder`, `hole-filler` (auto-selected from the model name), with multi-file context injection (Qwen `<|file_sep|>`, Codestral `+++++ path`, StarCoder `<file_sep>`).
- Semantic retrieval and completion extras: configure `embeddingModel` (and optional `embeddingBaseUrl`) to append top semantic workspace matches to FIM context; `terminalContext` appends recent approved terminal output and optional `clipboardContext` (default off) appends sanitized clipboard text (`// Clipboard:`, 2000 chars). Post-processing strips FIM sentinels/placeholders and markdown fences, collapses repeated trailing lines/paragraphs and trailing blank lines. Set `candidates` (1–4) to request multiple completions and cycle them with `Alt+]` / `Alt+[`. `Alt+N` (Next Edit) asks the chat model for a single patch at the cursor, stages it through `winc/writeFile` and opens the diff for keep/undo review. `winc/completion` runs in transform mode (`"transform": true`), filtering LSP items whose `insertText` duplicates the active ghost suggestion.
- Chat-only custom gateways (no legacy `/completions`, e.g. Magpie): if `{base}/completions` returns 404/405/501 or HTML, the plugin automatically falls back to `{base}/chat/completions` with a code-continuation prompt (file path, context, code before/after cursor) and streams `delta.content` (reasoning content is ignored). The request uses `reasoning_effort: "low"` and a ≥512-token budget so reasoning models still produce content (retried without `reasoning_effort` if the gateway rejects it with 400). A Base URL already ending in `/chat/completions` uses this path directly.
- **Cross-file context**: recently edited ranges, open tabs, workspace-bounded imports (Python / Rust / JS-TS / quoted includes), BM25-ranked snippets, **LSP definitions / hover**, and nearby **LSP diagnostics** from Winc's attached language servers, assembled into a KV-cache-friendly pinned header (per 16-line bucket / 45s TTL). Three context budgets (`compact` / `balanced` / `large`).
- **Continue-style model config**: point `configFile` at a JSON file with `models` and `roles`; the `autocomplete` role overrides provider, model, base URL, template and a declared secret key name (`deepseekApiKey` / `codestralApiKey` / `customApiKey`). The file is watched and reloaded on change.
- Completion cache (LRU) for repeated contexts, shown as `local` hits in the status bar tooltip.
- Debounced triggering (fast triggers are snappier; manual trigger via `Alt+\`), yields Tab to LSP completion popups when a language server is attached, skips reads on sensitive files, and honors `.winc-completeignore` (gitignore syntax).
- API keys are stored in the system credential store (Winc `secret` settings, read via `winc/getSecret`).

## Setup

1. Load the plugin in Winc: **Settings → Plugins → Add Plugin → Load Development Plugin** and pick `plugins/winc-complete` (the `.winc-bin/` folder must contain the built binary).
2. Approve the requested permissions (`file`, `edit`, `process` for `.winc-bin/winc-complete`, plus `commands` and `terminals` for the Winc editor-command/terminal features). Upgrading from an older version changes the activation signature, so Winc asks you to re-approve the plugin.
3. Open the chat panel **gear** (settings) to configure every non-secret option (provider, models, FIM, embeddings, Agent, rules) in categorized sections. API keys are the only settings shown in **Settings → Plugins → Winc Complete** (the Winc credential store cannot be written from the panel).

## Chat Panel (P2)

- Open with **`Ctrl+Alt+C`**, the **`Winc Complete Chat` button on the tab bar**, or right-click selected code → **Add Selection to Winc Complete Chat**.
- Selection quick actions: right-click selected code → **Winc Complete: Explain Selection** or **Winc Complete: Fix Selection** opens the panel, attaches the selection, and immediately sends `/explain` or `/fix`. On Winc builds without the `winc/showPage` request (0.4.0, protocol revision 47) the selection is still attached and the reply generated; a notice asks you to open the panel with the tab-bar chat button.
- Press `Enter` to send (`Shift+Enter` for a newline), `Esc`/`Stop` or click **Stop** to abort a reply.
- Slash commands: `/explain`, `/fix`, `/test`, `/doc`, `/refactor` (applied to attached code context), `/export md|html`, `/compact` (summarizes older turns locally, keeping the last 2 user turns), and `/clear` (clears current conversation without calling the model). Workspace custom commands from `.winc-complete/commands/*.md` and MCP prompts `/mcp:<server>:<name>` are supported too (see below).
- **Long conversation compaction**: `/compact` (or automatically when a conversation exceeds 40 messages or 80,000 characters, keeping the last 4 user turns) replaces older messages with a local summary of earlier requests and tools used. The summary is shown as a **Conversation summary** card, persisted with history, and injected as a system message for later Chat/Agent requests.
- **Export**: the header export icon saves the current conversation as Markdown (`winc-complete-chat-<slug>-<timestamp>.md`); `/export html` (or `/export md`) exports the current conversation as a self-contained, escaped HTML document (light/dark styles, headings, code blocks, tool calls, usage) or Markdown. In History view, **Export all (Markdown)**, **Export JSON**, and **Export all (HTML)** write `winc-complete-history-<timestamp>.md/.json/.html`. Files are written to the workspace root via Winc's staged write + keep flow.
- **Attach selection** attaches the current editor selection (or whole file if nothing is selected) as context. Attached chips show above the input box and can be removed with `×`. With `autoContext` enabled (default), sending a message with no explicit context automatically attaches the active selection (or the whole active file); sensitive/ignored files are skipped.
- **Attach files** attaches all currently open editor documents (up to 6, clipped to 12k chars each). In the message text, `@file:path` (or `@path/to/file`) adds a workspace file; add a 1-based line range with `@file:path:10-20` or a single line with `@file:path:7` to attach just those lines (clamped to the file length, errors shown as a notice). `@symbol:name` adds that symbol's source as context: when the active file has an attached language server it uses `textDocument/documentSymbol` (full symbol range, including nested members), falling back to workspace grep lines when LSP is unavailable or the symbol is not found. Click the image button in the composer toolbar (via `winc/chooseFile`) or write `@image:path` to attach png/jpg/gif/webp images (≤5 MB, up to 4 per message), sent as OpenAI `image_url` parts or Anthropic base64 image blocks. `@codebase` runs semantic retrieval over the cached workspace embedding index (configure `embeddingModel`, optional `embeddingBaseUrl`), `@terminal` attaches recent approved command output or live output from the Winc terminal opened with the composer terminal button, `@clipboard` reads the OS clipboard (max 20k chars), and `@prompt:name` attaches a reusable prompt file from `.winc-complete/prompts/<name>.md` (or an explicit workspace `.md` path). Typing an `@` token shows an inline suggestion card above the composer with built-in mentions, saved prompts and workspace files; click a suggestion to insert it.
- Every user message has an **Edit** button (loads its text back into the composer and removes that turn onward for resending); every plain assistant reply has a **Retry** button to regenerate from there.
- **History** view supports search (filters conversations by title or message content as you type), **Rename** (via Winc's input prompt), two-step **Delete** (Delete → Confirm delete), conversation/message **Pin** buttons (pinned conversations sort first, pinned messages appear in a **Pinned messages** card), and **Import JSON** (via `winc/chooseFile`). Each message can create a **Branch** conversation from that point. Each assistant reply shows its own token usage line (`Tokens: N in / M out · cache H hit / X miss`, localized) with estimated cost when pricing is known (override via `<workspace>/.winc-complete/pricing.json`), persisted in history and included in Markdown/JSON exports; the composer footer shows cumulative tokens/cost and a context-window hint (`Context: 12.3k / 128k tokens (10%)`). Type `/` to open the command palette and `/help` for the commands/mentions card.
- Replies containing fenced code blocks show an **Apply code** button that replaces the attached selection (or the current editor selection/caret) with the first code block; edits are one undo unit (`Ctrl+Z`).
- After a plain assistant reply, **Regenerate** removes that reply and asks the model again with the same history (and the attached context of that turn when still available).
- **Project rules**: set `rulesFile` to a Markdown file, or leave it empty to auto-load `AGENTS.md`, `.winc-complete/rules.md`, and `.winc-complete/rules/*.md` from the workspace root. Rules are appended to the Chat and Agent system prompts on every turn (max 6000 chars). Rule files can use frontmatter `globs` to apply only when the active editor file matches (see below).
- **New** starts a new conversation, **History** lists saved conversations (up to 20 persisted locally), **Clear** empties the current one.
- Chat model selection precedence: `chat` role in `configFile` (`roles: ["chat"]`, keys `provider`, `model`, `baseUrl`/`apiBase`, `apiKey`) → `chatModel` setting → provider default. DeepSeek defaults to `deepseek-flash` with automatic fallback to `deepseek-chat` on model errors.

### Panel layout & in-page settings

- The header has a compact **＋** menu and compact icon buttons: **search** (search in conversation), **history** (conversations), **gear** (in-page settings), and **trash** (clear current conversation), with the active model label below. The **＋** menu always lists an **Agent backend** group (Built-in Agent, Claude Code, Codex, Gemini CLI, Cline, Qwen Code, Custom ACP; the active one is marked `current`) so you can switch directly without opening settings — picking an ACP choice saves the backend/preset override, starts a fresh Agent conversation, and Custom ACP opens the Agent & context tab if no command is configured; when the ACP backend is active it also offers new ACP conversation, refresh/load/resume sessions, close/delete current session, and sign in. The search icon opens a message filter input; matching messages are shown in place with a `Showing N matching messages for "query".` / `No messages match "query".` line (content and tool-call names/arguments are searched).
- The composer shows a tip banner, attached-context chips, the multiline input, and a bottom toolbar: **＋** (attach selection/file), **file** (attach open files), the **`Mode: Chat/Agent` switch** (Chat = plain conversation without tools; Agent = can read/edit files, run commands and use MCP with approvals, or use an external ACP agent when `agentBackend=acp`; switching resets the ACP session), a **Reasoning** dropdown (`Reasoning: default` plus the active model's configured tiers; sends `reasoning_effort`/`think`/`output_config.effort` per provider and persists the choice per model; hidden when the active model has no reasoning enabled), a **model** dropdown (`quick_model`, shown whenever at least one profile model exists — grouped by service with `Display name · model id` and a final **Manage models…** entry that opens the Model & service settings tab; hidden for ACP Agent mode, where the agent's own model/options are shown), approval-policy dropdown (`Ask every time` / `Auto edits` / `Auto all`; hidden for ACP Agent mode), **Regenerate**, and **Send/Stop**.
- **History** shows session cards with title, last-message preview, relative time (`just now`, `8mo ago` / `刚刚`, `8 个月前`), rename/delete buttons, live search, and **More (N)** pagination (8 visible, +20 per click).
- Click the **gear** button to open the tabbed in-page settings view: **Model & service** (deepseek-harness-style provider cards: add/delete/activate services, service name, provider type, API base URL, chat model and FIM completion model selectors, model list rows with model id, display name, context window, max output tokens, Text/Image input-type checkboxes, a Reasoning levels toggle with tier dropdown + editable API value rows (add/delete levels) and a supported parameters field, **Add model**, **Fetch available models** from `/models` or `/api/tags` opens a **Select models** floating popup (search, select all/clear all, checks pre-checked for current models; **Update list** replaces the profile model list with the checked models and backfills display name, context window, max output tokens, text/image input support, reasoning levels and supported parameters from the `/models` response), plus config file, **Test connection**, API key status + help), **Inline completion** (FIM template, context size, multiline, debounce, candidates, disabled languages, terminal/clipboard context), **Embeddings** (embedding model/base URL), **Agent & context** (`agentBackend`, ACP preset/command, approval policy, always-allow tools, `autoContext`, `autoTitle`, MCP server status + **Refresh MCP**, context window override), and **Project rules** (`rulesFile`). The active service drives Chat, Agent and FIM. **Save** writes the values to `%APPDATA%\winc-complete\panel-settings.json` (override with `WINC_COMPLETE_PANEL_SETTINGS`); **Reset to defaults** deletes the file; **Cancel** discards the draft. API keys are never stored there and remain in Winc's credential store per provider type (custom services share `customApiKey`; the Winc plugin settings page shows only the four API key fields).
- **Test connection** sends a minimal chat request (`max_tokens: 1`, `"ping"`) using the values currently typed in the form, including unsaved edits and the API key fetched from Winc's credential store. Success shows `Connection OK: HTTP 200 · model … · N ms`; failures show a red line with the cause (missing API key, empty base URL/model, invalid URL, network/timeout errors, or HTTP status + provider error message with hints for 401/403, 404 and 429). Results clear when a field changes or the view closes.

### Custom slash commands & scoped rules

- Drop a Markdown file at `.winc-complete/commands/<name>.md` to define `/name`. Optional frontmatter sets `description:`, and the body may use `$ARGUMENTS` (replaced with the text after the command); without the placeholder, arguments are appended. Built-in commands take precedence and custom names are shown in the empty-chat hint and composer placeholder.
- Rule files in `.winc-complete/rules/*.md` (or an explicit `rulesFile`) can scope themselves with frontmatter:

```markdown
---
globs: ["src/**/*.rs", "tests/**"]
---
Write tests alongside each new function.
```

`globs` accepts a JSON array, comma-separated list, or YAML `- pattern` list; `always: true` disables glob filtering. Scoped rules apply only when the active editor file's workspace-relative path matches; matching files are combined into one rules block.

## Agent Mode (P3)

Click **`Mode: Chat`** in the chat header to switch to **`Mode: Agent`**. In Agent mode the chat model can call tools (requires a model with tool-calling support, e.g. `deepseek-chat`/`deepseek-flash`):

| Tool | Approval | Description |
| --- | --- | --- |
| `read_file` | auto | Read numbered lines (optional `start_line`/`end_line`); prefers the open editor buffer |
| `list_dir` | auto | List a workspace directory |
| `grep_search` | auto | Substring search across workspace files (`path`, `case_sensitive`) |
| `file_glob` | auto | Find files by glob (`**/*.rs`) |
| `edit_file` | **yes** | Replace a unique `old_string` with `new_string` (`replace_all` supported) |
| `create_file` | **yes** | Create a new file with content (fails if it exists) |
| `run_command` | **yes** | Run a shell command in the workspace root (`winc/run`, timeout 1–120 s) |
| `run_background_command` | **yes** | Start a long-running command in a Winc terminal (`winc/openTerminal`, workspace-bounded `cwd`); returns the terminal id for `read_terminal_output` |
| `read_terminal_output` | auto | Read output from a tracked background terminal (`id` optional = latest, `limit` default 8000, 100–20000; shows truncation and exit status) |
| `apply_patch` | **yes** | Apply a `*** Begin Patch` block with one or more `*** Update File:` / `*** Add File:` / `*** Delete File:` / `*** Move to:` sections (up to 20 files; updates/adds staged, deletes/moves direct) |
| `get_diagnostics` | auto | Read language-server diagnostics (errors/warnings) for an open file or active editor |
| `get_symbols` | auto | List symbols with line numbers for an open file or active editor |
| `find_references` | auto | Find language-server references at a 1-based line/column in an open file |
| `fetch_url` | **yes** | GET an `http(s)` URL (20s timeout, ≤512 KB, HTML converted to text, ≤20k chars); cloud metadata hosts are blocked |
| `update_todo` | auto | Replace the visible task list (`pending` / `in_progress` / `completed`) shown in the panel's Todo card |
| `delete_file` | **always** | Delete a single workspace file (direct filesystem delete; not tracked in the staged review card; always asks even under `approvalPolicy=auto`, approval shows file size) |
| `move_file` | **always** | Move/rename a workspace file (`path`, `to`, optional `overwrite`; always asks even under `approvalPolicy=auto`, approval shows source size and whether/which destination is overwritten) |
| `run_editor_command` | **yes** | Run an allowed Winc editor command via `winc/runCommand` |
| `send_editor_keys` | **yes** | Send a Vim key sequence via `winc/sendKeys` (requires Winc Vim mode) |
| `search_codebase` | auto | Semantic search over workspace chunks using the embedding index; falls back to text search when no `embeddingModel` is configured |

- Write/command tools pause with an approval card showing a readable preview (old/new lines for edits, content for new files, command + timeout for shell calls); choose **Allow once**, **Always allow** (saves the tool to the global `alwaysAllowTools` override list so new conversations skip approval too), or **Deny**. Denied calls are reported back to the model.
- Background terminals started by `run_background_command` appear in a **Background commands** card at the top of the chat with their `#id command` and **Show** / **Kill** / **Close** buttons (`winc/showTerminal` / `winc/killTerminal` / `winc/closeTerminal`); **Close** removes the entry from the tracked list. `winc/terminalExited` appends the exit/signal status (e.g. `(exit 0)`), and New/Clear/mode switch/conversation or workspace change closes tracked terminals automatically.
- **Approval policy** (`approvalPolicy` setting): `ask` asks for every write/command (default); `edits` auto-approves `edit_file` and `create_file` while `run_command` still asks; `auto` auto-approves everything including shell commands. Policy-allowed calls run without an approval card; **Always allow** and **Deny** remain available on cards for calls that still ask.
- File writes go through `winc/writeFile` and are staged by Winc; modified files appear in a **Modified files (pending review)** card with a **Diff** button per file (`winc/showDiff`, before/after staged text), **Keep changes** / **Undo changes** buttons (`winc/keepChanges` / `winc/rejectChanges`), and a row per change hunk with its own **Undo hunk** button. Undoing a hunk rewrites the staged file with that hunk reverted (the Diff view updates accordingly); undoing the last remaining hunk unstages the file with `winc/rejectChanges` (and discards a newly created file).
- Paths are restricted to the workspace; built-in sensitive files and `.winc-completeignore` entries are blocked for reads and writes.
- The panel shows a **Todo** card at the top of the chat when the agent uses `update_todo` (or an ACP agent sends a `plan` update), with progress (`1/3`), `✓` / `◐` / `○` status marks and a **Clear** button; the list resets on new/clear/conversation or mode switch.
- `fetch_url` asks for approval with a `GET <url>` preview; after approval the page/API text is returned to the model (never put secrets in URLs). HTML scripts/styles are stripped and the output is truncated.
- **MCP prompts**: if a connected MCP server advertises `prompts`, type `/` to see `/mcp:<server>:<name>` entries (also in `/help`). Sending `/mcp:<server>:<name> [key=value ...] [extra text]` calls `prompts/get` and sends the rendered prompt text as the user message (quoted `key=value` values, single-argument shorthand, required arguments validated; missing arguments keep the draft and show a notice).
- **MCP status & reload**: the Agent & context settings tab lists connected servers with tool/prompt counts and provides **Refresh MCP**; `.winc-complete/mcp.json` and `.mcp.json` are also watched via `winc/watchFiles`, so edits reconnect servers automatically via `winc/filesChanged`.
- **MCP tools**: configure stdio servers (`command`/`args`/`env`), Streamable HTTP servers (`url`/`serverUrl`, optional `headers`, optional `type: "http"`), or legacy HTTP+SSE servers (`type: "sse"`) in `.winc-complete/mcp.json` (or `.mcp.json`) in the workspace root:

```json
{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "env": {}
    },
    "remote": {
      "type": "http",
      "url": "https://example.com/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    },
    "oauth-remote": {
      "type": "http",
      "url": "https://example.org/mcp",
      "auth": "oauth"
    }
  }
}
```

  On workspace load the plugin connects each server, runs `initialize` and `tools/list`, and exposes its tools to the built-in Agent as `mcp__<server>__<tool>` with their input schemas. Servers advertising resources/prompts additionally expose synthetic `mcp__<server>__list_resources` / `read_resource` / `list_prompts` / `get_prompt` tools. Every MCP tool call requires approval (the card shows `mcp <server>/<tool>` and the arguments) and runs with a 30s timeout; results are returned to the model. HTTP servers use Streamable HTTP (JSON-RPC POSTs, `application/json` or `text/event-stream` replies, `Mcp-Session-Id` and `MCP-Protocol-Version` headers); `type: "sse"` uses the legacy HTTP+SSE handshake (GET stream `endpoint` event + POST endpoint). Server-initiated `ping`/`roots/list` requests are answered, `tools/list_changed`/`resources/list_changed` notifications trigger a reconnect/tool refresh, and call errors on a dead connection trigger auto-reconnect. `auth: "oauth"` (or `oauth: true` / an `oauth` object with `clientId`, `clientSecret`, `authorizationUrl`, `tokenUrl`, `registrationUrl`, `scopes`, `redirectPort`) enables OAuth 2.1 discovery, dynamic client registration, PKCE S256, localhost callback and token refresh; tokens are cached in `%APPDATA%/winc-complete/mcp-tokens.json` (override `WINC_COMPLETE_MCP_TOKENS`). Connections are stopped when the workspace changes or Winc exits.
- Up to 12 model steps per turn; **Stop** cancels the whole turn including pending approvals.
- This adds broad `process` permission so approved `run_command` calls can run; commands only execute after your approval.

## External ACP Agent (v0.0.2)

Set `agentBackend` to `acp` to run Agent mode through an external [Agent Client Protocol](https://agentclientprotocol.com) v1 agent instead of the built-in tool loop (Chat mode and FIM completion are unchanged). The chat header then shows `ACP · <agent>`.

- Pick a preset with `acpAgent` (registry ids/aliases such as `pi-acp`, `opencode-v2`, `kimi-code`, `antigravity-acp`, `github-copilot-cli` and `mi-agent` are accepted): `claude` (`npx -y @agentclientprotocol/claude-agent-acp`), `codex` (`npx -y @agentclientprotocol/codex-acp`), `gemini`, `copilot`, `cursor`, `opencode`, `pi`, `cline`, `qwen`, `kimi`, `goose`, `amp`, `auggie`, `kilo`, `antigravity`, `mi` (`mi acp`, from miyu-agent/mi; install the `mi` CLI first), or `custom` with your own command line in `acpCommand` (e.g. `my-agent --acp`). Installed CLIs are preferred when on `PATH` (for example `opencode acp`, `kimi acp`, `agy acp --process-per-session`); npm-based agents fall back to `npx -y …` (`opencode-ai`, `pi-acp`, `@github/copilot`, `@moonshot-ai/kimi-code`, `@augmentcode/auggie`, `@kilocode/cli`). When `npx` is not on `PATH`, the plugin resolves Node installed through `fnm` (the default alias) and runs npm's `npx-cli.js` directly, prepending Node's directory to the child `PATH`; the `pi` preset also passes `PI_ACP_PI_COMMAND` for the installed `pi` CLI. `cursor` uses `cursor-agent acp`, `goose` uses `goose acp` and `amp` uses `amp-acp`. Agents handle their own model sign-in, so no plugin API key is used.
- The agent process starts lazily on the first Agent prompt and its session is reused across turns. It is restarted/reset on New/Clear, conversation or mode switch, settings change, workspace change, agent exit, or Stop (`session/cancel`). Each conversation remembers its ACP session id (`acp_session_id` in chat history); reopening an archived conversation after closing its tab or restarting the plugin resumes that session with `session/resume` when the agent advertises resume support, otherwise loads it with `session/load` when the agent advertises `loadSession` (replaying its history into the transcript, with local history backed up/restored if no replay arrives and a fresh `session/new` fallback if loading fails), or starts `session/new` when neither is available. Clearing the conversation, closing the active ACP session, deleting it, or importing history clears the stored id. Each conversation also persists its own agent backend/preset (`agent_backend`, `acp_agent`): switching an ACP preset or Built-in Agent from the top-right **＋** menu only applies to the new/reset active tab and never resets or unifies other tabs' ACP agents or running sessions. New tabs inherit the current conversation's agent choice, and reopening history conversations or restarting the plugin restores each conversation's saved preset and resumes its session with the matching agent. Saving/resetting page settings and Winc settings changes apply changed agent defaults only to the active conversation while other open conversations keep their own choices; workspace changes still reset all tabs.
- The top-right **＋** menu switches directly to an ACP preset (Claude Code, Codex, Gemini CLI, GitHub Copilot, Cursor, OpenCode, pi, Cline, Qwen Code, Kimi Code, goose, Amp, Auggie CLI, Kilo, Google Antigravity, mi, Custom ACP) or back to the Built-in Agent without visiting settings, and manages ACP sessions: **New ACP conversation**, refresh `session/list` (with **Load more ACP sessions** when paginated), load/resume stored sessions, close/delete the active session, fork the current session when the agent advertises experimental `session/fork`, and sign in when the agent advertises auth methods. Once sessions are loaded the menu also offers **Search ACP sessions…**, which opens a searchable picker above the composer (filter by title, session id, cwd or timestamp; Refresh and Load more actions inside the picker; selecting a row loads or resumes that session). Agent-type methods call `authenticate`; terminal-type methods (`type: "terminal"`, `args`, `env`) reopen the configured agent invocation in an interactive Winc terminal via `winc/openTerminal` (client capability `auth.terminal` is advertised), append the method args and merge its env, and show the terminal id in a notice. A zero exit status retries the prompt that failed with an auth error automatically (`ACP sign-in completed — retrying the last prompt…`); non-zero exit reports the failure. Workspace `.winc-complete/mcp.json` (fallback `.mcp.json`) servers are forwarded as `mcpServers` on `session/new`/`session/load`/`session/resume`. Extra workspace folders reported by Winc are forwarded as `additionalDirectories` on `session/new`/`session/load`/`session/resume`/`session/fork` when the agent advertises `sessionCapabilities.additionalDirectories` (remote folders are skipped, and `winc/foldersChanged` updates the folder list without changing the main workspace root). `usage_update` notifications show as `ACP usage: used / size tokens (pct%)` with optional cost.
- Set `acpInitCommand` (panel field **ACP init command**) to run shell commands before each ACP launch for any preset or custom command, e.g. `fnm use 26`, `source ~/.nvm/nvm.sh && nvm use 22`, `set VAR=1`, or `fnm exec --using=26 -- {command}` (`{command}` is the agent command; without it the command is appended with `&&`; multiple lines join with `&&`). A bare `fnm use …` automatically loads the `fnm` environment first (`fnm env --shell cmd` on Windows, `eval "$(fnm env --shell bash)"` on Unix). With an init command set, npm presets use bare `npx -y …` so the Node/npx selected by the init shell is respected. The settings file key is also `acpInitCommand`.
- Streaming updates render in the transcript: `agent_message_chunk` / `agent_thought_chunk`, replayed `user_message_chunk` user messages during `session/load`/`resume`, tool calls (`tool_call`, `tool_call_update`), plans (`plan` plus experimental `plan_update` items/markdown/file and `plan_removed`, shown in the Todo card and tracked per plan id), modes/config options (`session/set_mode`, `session/set_config_option`), usage updates, and available commands. Agent-advertised slash commands are accessed through the `/` palette (listed first in a scrollable list with all matches) and `/help`, not in a permanent row above the composer. Command `input.hint` values from `availableCommands` are shown (`args: <name>` / `参数：<name>`); namespace commands fold into clickable next-level menus (colon groups such as typing/selecting `/morph` open `/morph:plan`, `/morph:work`, …; hyphen families with an existing parent command such as `/goal` open the main `/goal` command plus `/goal-contract`, `/goal-status`, …); commands whose `input.hint` enumerates options (such as `on|off|toggle` or `all | one-at-a-time`) show clickable next-level option buttons in the palette or argument bar. Choosing a command, group child, or option only inserts the completed `/command … ` text into the composer and never sends automatically; commands with a free-form hint keep the argument bar with its Cancel button, and the user confirms or edits arguments before pressing Enter/Send. Command descriptions and button tooltips are clipped to Winc's strict `winc/update` node limits (tooltip at most 500 characters), so long agent skill descriptions can no longer make Winc reject the whole slash-palette update. Submitting one sends the raw `/command …` text to the agent (taking precedence over colliding plugin commands such as `/compact` and `/export` and skipping auto-attached context). Thinking/model/mode selectors label their setting (`Model:` / `模型：`, `Thinking:` / `思考：`, `Mode:` / `模式：`), collapse duplicate session modes that mirror a config option (pi-acp exposes thinking both ways), and stay in sync across `current_mode_update` / `config_option_update`. Boolean config options are supported end-to-end: the client advertises `session.configOptions.boolean` and sends `session/set_config_option` with `type: "boolean"` plus the boolean value. Plan updates are supported end-to-end: the client advertises `plan`, tracks `plan_update` items/markdown/file and `plan_removed` per plan id, and flattens them into the Todo card. Session notices and context compaction are supported end-to-end: the client advertises `session.notices` and `session.compaction`, displays `notice` updates in the composer notice, and tracks `compaction_update` / `compaction_summary_chunk` per compaction id in an `acp_compaction_card` (status, summary, failure reason). Attached context is sent as embedded `resource` prompt blocks (`file://` or `winc-complete://context/...` URIs with line-range fragments when known) when the agent advertises `embeddedContext`, with the text fallback used otherwise. Auth-related errors show `ACP agent requires sign-in — open + → Sign in to ACP agent.`; after sign-in succeeds, the last prompt that failed with an auth error is retried automatically once (the notice shows `— retrying the last prompt…`). `session_info_update` notifications update the matching session-list entry (`title`/`updatedAt`) and the current conversation/tab title, and `session/list` titles are applied after load/resume/refresh; manually renamed conversations keep their title (`title_locked`). Process-exit errors (`-32099`) show the effective launch command plus the full captured stderr tail (up to 64 KiB), and panel errors/notices are displayed completely (multi-line logs in monospace) without truncation. `initialize` / `session/new` / `session/resume` time out after 45 seconds (`-32098`, overridable with `WINC_COMPLETE_ACP_TIMEOUT_MS`) and reset the connection instead of leaving the panel on `Connecting to the ACP agent…`. Preset launches prefer the `fnm` default Node over an older `npx` on `PATH` and prepend that Node directory to the child `PATH` (with a matching `pi` shim preferred for the `pi` preset).
- ACP sessions are prewarmed: choosing an agent, entering Agent mode, New/Clear or saving settings connects and creates the session before the first prompt. The composer bottom toolbar shows the agent's `configOptions` (model, thought/effort, mode selects and boolean options) plus session modes; changing them calls `session/set_config_option` / `session/set_mode` (a failed call keeps the previous value and shows the error), while the built-in provider quick-model and reasoning selectors are hidden in ACP Agent mode. Prompts sent during setup wait for the ready session instead of opening a second one. Select config options with more than 12 choices render as a compact value button instead of a native dropdown; clicking it opens a searchable picker above the composer (search by display name, raw value or description, current choice highlighted) and selecting an option sends `session/set_config_option`.
- `session/request_permission` is shown with the same approval card; **Allow once** / **Always allow** / **Deny** select the matching `allow_once` / `allow_always` / `reject_*` option (falling back to `cancelled` when no matching option exists).
- `fs/read_text_file` prefers the open editor buffer and respects privacy rules. `fs/write_text_file` is workspace-bounded, blocked for sensitive/ignored files, and staged through Winc (`winc/writeFile`) so changes appear in the pending-review card with Diff / Keep changes / Undo changes. Client terminal capabilities are supported (`terminal/create`, `terminal/output`, `terminal/wait_for_exit`, `terminal/kill`, `terminal/release`, advertised via `terminal: true`) with workspace-bounded cwd, output limits and cleanup on reset/stop; each terminal is tagged with its owning ACP connection so one tab's reset/disconnect cannot access or kill another tab's terminals. `winc/terminalExited` is routed to the owning tab (background command, `@terminal` context, or ACP sign-in). Other client methods are answered with `method not found`. `$/cancel_request` dismisses a pending permission card and answers `cancelled`.

## Winc editor integration

- **Clickable paths**: tool results containing `path:line[:column]` get **Open** buttons that call `winc/openFile` to jump to the file and position.
- **Reveal / pickers**: `winc/reveal` scrolls the chat page to pending approval cards and the `/help` panel; the settings **Pick** button uses `winc/showPick` for chat model selection; `winc/chooseFile` powers image attachment and history import.
- **Diagnostics / decorations / line marks**: LSP diagnostics fetched for FIM context are published through `winc/setDiagnostics`; the active ghost suggestion marks the cursor line with a `winc/setDecorations` `AI` decoration; staged agent edits send `winc/setLineMarks` added/modified/deleted marks (cleared on keep/undo/reject).
- **Terminal integration**: the composer terminal button opens a Winc terminal via `winc/openTerminal`; `winc/listTerminals` + `winc/terminalOutput` poll its output into `@terminal` context and `winc/terminalExited` stops polling.
- **Editor commands and formatting**: agent tools `run_editor_command` and `send_editor_keys` call `winc/runCommand` / `winc/sendKeys`; `main.formatting` registers the plugin as a formatting provider for all languages and handles `winc/format` (rustfmt, ruff/black, prettier, gofmt, clang-format, or `WINC_COMPLETE_FORMATTER` override), returning whole-document `edits`.
- Plugin chat history is display-only in ACP mode (the agent keeps its own session context), and switching conversations resets the ACP session.

## Shortcuts & Status Bar

| Action | Shortcut | Notes |
| --- | --- | --- |
| Accept suggestion | `Tab` | Native Winc ghost-text acceptance |
| Dismiss suggestion | `Esc` | Also cancels any in-flight request |
| Trigger completion now | `Alt+\` | Bypasses disabled languages and error cooldown |
| Pause / resume auto completion | `Alt+Shift+I` | Or click the status bar item |
| Open chat panel | `Ctrl+Alt+C` | Side panel chat |

The status bar item shows the model short name, or `No Key` / `No URL` / `No Model` / `Paused` / error labels (`Auth Error`, `Rate Limit`, `No Balance`, `API Error`, `Network Error`). Hover shows provider/model, request count, token totals and KV-cache hit ratio. Clicking an error clears its cooldown; otherwise it toggles pause.

## Settings

All non-secret settings below are edited from the chat panel **gear** settings view and saved to `%APPDATA%\winc-complete\panel-settings.json`; the Winc plugin settings page only exposes the API key fields (`deepseekApiKey`, `codestralApiKey`, `customApiKey`, `anthropicApiKey`).

| Setting | Default | Description |
| --- | --- | --- |
| `provider` | `deepseek` | `deepseek`, `codestral`, `ollama`, `custom`, `anthropic` |
| `deepseekApiKey` / `codestralApiKey` / `customApiKey` / `anthropicApiKey` | *(keychain)* | Stored in the Windows credential store; set via Winc → Settings → Plugins → Winc Complete |
| `baseUrl` | `""` | Custom endpoint base (e.g. `https://host/v1`) or non-default Ollama host |
| `model` | `""` | Override the provider's default model (required for `custom`) |
| `template` | `auto` | FIM template for custom endpoints |
| `contextSize` | `balanced` | `compact` / `balanced` / `large` prefix, suffix and max-token budgets |
| `multiline` | `auto` | `auto` / `always` / `never` |
| `debounceMs` | `250` | Typing pause before requesting a completion (50–3000 ms) |
| `disabledLanguages` | `markdown,plaintext` | Comma-separated language ids where auto-trigger is skipped |
| `configFile` | `""` | Optional Continue-style JSON config with `models` + `roles`; the `autocomplete` role overrides provider/model/base URL/template |
| `chatModel` | `""` | Chat model override for the chat panel (`chat` role in `configFile` takes priority) |
| `rulesFile` | `""` | Optional Markdown rules file injected into Chat/Agent system prompts; empty auto-detects `AGENTS.md`, `.winc-complete/rules.md` and `.winc-complete/rules/*.md`. Frontmatter `globs` scopes a file to matching active files (`always: true` opts out) |
| `autoContext` | `true` | Automatically attach the active editor selection (or current file) when sending with no explicit context |
| `autoTitle` | `true` | Generate a short conversation title with the chat model after the first assistant reply (small extra request, manual renames kept; ACP chats use normal title behavior) |
| `approvalPolicy` | `ask` | Agent approvals: `ask` every time, `edits` auto-approve file edits, `auto` auto-approve everything including commands |
| `agentBackend` | `builtin` | Agent backend: `builtin` tool-calling loop or `acp` external ACP agent |
| `acpAgent` | `claude` | ACP preset when `agentBackend=acp`: `claude`, `codex`, `gemini`, `copilot`, `cursor`, `opencode`, `pi`, `cline`, `qwen`, `kimi`, `goose`, `amp`, `auggie`, `kilo`, `antigravity`, `mi`, `custom` (registry aliases accepted) |
| `acpCommand` | `""` | Custom ACP agent command line used when `acpAgent=custom` (overrides the preset) |
| `acpInitCommand` | `""` | Optional shell command(s) run before starting any ACP agent (e.g. `fnm use 26`, `source ~/.nvm/nvm.sh && nvm use 22`); supports `{command}` for the agent command and auto-initializes the `fnm` environment for `fnm use …` |

### Multi-tab sessions

The chat header shows a session tab bar (`session_tabs`) with one tab per open conversation, a `●` running indicator for streaming/prewarming tabs, a close `×` per tab and a `+` button for a new tab. Each tab keeps its own conversation messages, draft/attachments, ACP process and session, model/mode controls, pending approvals, todo list, edited files, background terminals and in-flight stream. Switching tabs does not stop ACP processes or recreate sessions; background streaming, tool calls and title generation are routed back to their originating tab. New chat (`+` menu / `+` tab button / New chat action) always opens a new tab even from an empty tab, with default labels disambiguated as `New chat #1`, `New chat #2`, …; History conversation clicks open or reuse a tab while all conversations remain in the shared history archive. Closing a tab stops its ACP process and stream; closing the last tab opens a fresh conversation while keeping the current Chat/Agent mode. Open tabs (order, active tab, per-tab Chat/Agent mode, non-empty composer drafts, attached context items and attached images) are persisted to `<chat-history>.tabs.json` (`WINC_COMPLETE_TABS_STATE` overrides the path) and restored on the next plugin start, so tabs and drafts survive Winc/plugin restarts; tabs whose conversation was deleted or whose state file is invalid are skipped safely, and ACP-mode tabs prewarm/resume stored sessions on open. Conversation history and each conversation's ACP session id remain persisted as before. Next Edit predictions are routed back to their originating tab if you switch tabs while one is in flight. A tab waiting for a built-in tool approval or ACP permission shows `! <title>` with a waiting-for-approval tooltip in the tab bar until resolved.

### Logs and diagnostics

All plugin logs (including DEBUG) are appended with UTC timestamps to `%APPDATA%\winc-complete\logs\winc-complete.log` (override with `WINC_COMPLETE_LOG_FILE`; when the panel-settings path is redirected, the log lives under `logs/` next to it; the file rotates to `.log.old` at 4 MiB). Logs include plugin startup, key Winc requests, ACP launch commands/environment/pid, initialize/session setup, ACP agent stderr, non-JSON stdout, timeouts and errors. Open **Settings → Logs** (`settings_tab:5`) to view the latest log in the panel and use **Refresh logs** / **Clear log file**. API keys are not written by the plugin.
| `embeddingModel` | `""` | Optional embedding model for `@codebase` semantic search and semantic FIM context (empty disables) |
| `embeddingBaseUrl` | `""` | Optional embedding endpoint base URL override |
| `terminalContext` | `true` | Append recent approved terminal output to FIM context |
| `clipboardContext` | `false` | Append sanitized clipboard text (`// Clipboard:`, 2000 chars) to FIM context |
| `candidates` | `1` | Inline completion candidates to request (1–4), cycled with `Alt+]` / `Alt+[` |
| `contextWindow` | `0` | Chat context window override in tokens (`0` = model-name heuristic); also trims old history before sending |
| `alwaysAllowTools` | `""` | Comma-separated agent tool names auto-approved in every conversation (also updated by **Always allow**) |

### Model config file example

```json
{
  "models": [
    {
      "roles": ["autocomplete"],
      "provider": "custom",
      "model": "qwen2.5-coder:7b",
      "baseUrl": "http://localhost:8000/v1",
      "template": "qwen-coder",
      "apiKey": "customApiKey"
    }
  ]
}
```

`apiKey` must name one of the plugin's declared secret settings (`deepseekApiKey`, `codestralApiKey`, `customApiKey`); the value itself still comes from the system credential store.

## Privacy & Permissions

- `file` — read the active document and workspace files for context.
- `edit` — required by Winc to show inline ghost text (`winc/setGhostText`); the plugin never writes files.
- `process` — runs the local `.winc-bin/winc-complete` engine over stdio JSON-RPC, and (Agent mode) approved `run_command` shell commands through Winc's `winc/run`.
- Sensitive files (`.env*`, keys/certificates, `id_rsa*`, config/script files named like `secret*`/`credential*`/`password*`, and `.git/`, `node_modules/`, `target/`, `.venv/`, `venv/`) never trigger completions, so their content is never sent to a model provider.
- Add a `.winc-completeignore` file (gitignore syntax) to the workspace root to keep additional paths out of completions and cross-file context; it is reloaded automatically when saved.
- When using a remote provider, the code prefix/suffix around the cursor, cross-file snippets, and LSP-resolved definitions are sent to that provider's API. Ollama stays on your machine.
- With `agentBackend=acp`, the external agent is a separate local process. It receives your prompts, attached context and workspace file content it requests; its own model sign-in and network calls are outside the plugin's control. Plugin-side file reads/writes still enforce workspace bounds, sensitive-file rules and `.winc-completeignore`.
- With the built-in Agent, `fetch_url` makes an HTTP(S) GET request from this machine to a URL chosen by the model, only after you approve the call; the response text is sent back to the model provider. The URL itself is shown in the approval card.

## Debugging

Set `WINC_COMPLETE_LOG=debug` before starting Winc to print diagnostics to stderr.

## License

[MIT](./LICENSE)
