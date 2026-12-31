# Changelog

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
