# Changelog

## 0.7.0

### Agent tools & diff review
- `apply_patch` tool: single-file `*** Begin Patch` blocks (`*** Update File:` / `*** Add File:`) with unique context matching, CRLF preservation, and approval preview; staged through `winc/writeFile` like other writes.
- LSP-backed read-only tools: `get_diagnostics` (`textDocument/diagnostic`), `get_symbols` (`winc/getSymbols`), and `find_references` (`textDocument/references`), all workspace-bounded and privacy-checked.
- **Diff button** per modified file in the review card, opening Winc's native diff view via `winc/showDiff` (before/after staged text) so each edit can be inspected before Keep/Undo.
- Tests: patch parsing/applying, diagnostics/symbols formatting, full e2e flow with patch + LSP tools + showDiff.

### Chat context & management
- **@ mentions**: `@file:path` (or `@path/to/file`) loads a workspace file into the turn context (privacy/ignore checked); `@symbol:name` searches the workspace for matching lines and attaches them as context.
- **Attach open files**: new `Attach files` composer button attaches all currently open editor documents (up to 6, clipped to 12k chars each).
- **Edit & resend**: every user message has an **Edit** button that truncates history from that message and loads its text back into the composer; every plain assistant reply has a **Retry** button that regenerates from that reply (in addition to the footer **Regenerate**).
- **Conversation management**: history view gains **Rename** (`winc/showInput`) and two-step **Delete** (Delete → Confirm delete) controls.
- **Token usage**: the footer shows cumulative chat tokens (`Tokens: N in / M out`) from OpenAI usage or Ollama eval counts.
- Tests: mention parsing, conversation/message editing, full e2e (mentions, usage, retry by index, edit-resend, rename, delete).

### FIM context & completion list
- **Diagnostics context provider**: when the document has an attached language server, FIM prefetches `textDocument/diagnostic` and adds nearby diagnostics (within 40 lines, up to 5, sorted by severity) to the cross-file header (`# ... (diagnostics)`), cached with the pinned header.
- **Manual completion list (`winc/completion`)**: manifest now declares `main.completion` for all languages. Automatic triggers return no items so the popup never competes with ghost text; a manual invoke (`Ctrl+Space`) returns the active ghost suggestion as a completion-list item (`insertText` at the cursor).
- Tests: diagnostics parsing/header inclusion, `winc/completion` invoked/automatic replies (unit + protocol e2e).

## 0.6.0

### Quick actions & config compatibility
- **Selection quick actions**: two new editor context-menu items — **Winc Complete: Explain Selection** and **Winc Complete: Fix Selection** (`main:dev.winc-complete.explain` / `.fix`). They open the chat panel, attach the current selection (or whole file), and immediately send the expanded `/explain` or `/fix` command in the current Chat/Agent mode.
- **Continue config compatibility**: `models` role entries now also accept Continue's `apiBase` (and `api_base`) field name as an alias for `baseUrl`.
- **Host compatibility for `winc/showPage`**: the request is only sent when `initialize.capabilities.requests` advertises it. Winc 0.4.0 (revision 47) has no `winc/showPage`, so quick actions still attach the selection and run, and show a `winc/notify` hint to open the panel from the tab bar; rejected `showPage` calls on newer hosts are surfaced as a notice and in-panel error instead of being ignored.
- Tests: e2e quick-action flow (explain + fix from selection without the page open), fallback `winc/notify` path without `winc/showPage`, `apiBase` role parsing.

## 0.5.0

### Project rules, approval policy, regenerate
- **Project rules**: new `rulesFile` setting; when empty, `AGENTS.md` then `.winc-complete/rules.md` in the workspace root is loaded automatically. Rules (trimmed, max 6000 chars) are appended to the Chat and Agent system prompts on every turn.
- **Approval policy**: new `approvalPolicy` choice setting — `ask` (default, every write/command asks), `edits` (auto-approve `edit_file` / `create_file`; `run_command` still asks), `auto` (auto-approve all tools including commands). The per-conversation **Always allow** button and **Deny** still work on top of it.
- **Regenerate**: new **Regenerate** / **重新生成** button next to Send after a plain assistant reply; removes that reply and asks the model again with the same history (and attached context when still available), in both Chat and Agent modes.
- Tests: approval-policy e2e, rules-injection e2e, retry session/page unit tests.

## 0.4.1

### Agent & Chat polish
- **Readable approval details**: the approval card now shows old/new line previews for `edit_file`, a content preview for `create_file`, and command + timeout for `run_command` (clipped) instead of raw JSON.
- **Always allow**: new `Always allow` / `总是允许` button on the approval card auto-approves that tool for the rest of the conversation (reset by New, Clear, switching conversations, or toggling the mode).
- **Interrupted turns are repaired**: before each model request, dangling tool calls without results and orphan tool results are dropped, so sending a new message after Stop or an error mid-agent-loop no longer produces invalid tool-call history.
- **Write safety on Stop**: a `winc/writeFile` that succeeds after Stop is still recorded in the modified-files review card; Stop now shows a localized notice.
- **Localization**: remaining tooltips (`Stop generating`, `Send message`, `Remove`) and the composer placeholder updated (includes `/doc`, `/refactor`, `/clear`).
- Clippy clean (`cargo clippy --all-targets -- -D warnings`).

## 0.4.0

### Built-in Continue-style Agent (P3)
- **Agent mode** toggle in the chat header (`Mode: Chat` / `Mode: Agent`): sends the OpenAI/Ollama `tools` schema with each request and runs a tool-calling loop (up to 12 model steps per turn).
- **Tools**: `read_file` (numbered lines, line ranges, prefers open editor buffers), `list_dir`, `grep_search` (substring, case option), `file_glob` (globset, respects `.gitignore`/hidden), `edit_file` (unique find-and-replace with CRLF handling), `create_file`, and `run_command` (shell via `winc/run`, 1–120s timeout, output truncated).
- **Workspace safety**: paths resolved inside the workspace only (canonicalized, `..` escapes rejected); built-in sensitive files and `.winc-completeignore` are blocked for reads and writes.
- **Approvals**: `edit_file`, `create_file` and `run_command` pause with an approval card showing the tool and pretty-printed arguments (`Allow once` / `Deny`); denied calls are reported back to the model and not retried.
- **Change review**: writes go through `winc/writeFile` (staged by Winc); edited files are listed with `Keep changes` / `Undo changes` buttons backed by `winc/keepChanges` / `winc/rejectChanges`.
- **UI**: tool-call cards, tool-result cards, approval card, modified-files review card, streaming updates for agent rounds; `Stop` cancels the whole turn (pending tool calls and approvals included).
- **Permissions**: adds broad `process` permission so approved `run_command` calls can execute through `winc/run` (previously only the plugin's own binary was allowed).
- **Chat input**: composer textarea increased to 5 lines (`minLines: 5`).

## 0.3.0

### Continue-style Chat panel (P2)
- **Chat page in the side panel** (`pages` `where: "panel"`): open via `Ctrl+Alt+C`, the `Winc Complete Chat` button on the tab bar, or the selection context menu item `Add Selection to Winc Complete Chat` (`main:dev.winc-complete.add-selection`).
- **Streaming chat replies** rendered as Markdown with incremental `winc/update` updates (~70 ms coalescing) and `anchor: "end"` bottom-pinning; `Enter` sends, `Shift+Enter` inserts a newline; `Stop` aborts the in-flight request and keeps partial text.
- **Chat models**: OpenAI-compatible `/chat/completions` SSE streaming (DeepSeek, Codestral/Mistral, custom) and Ollama native `/api/chat` NDJSON. Model selection precedence: `chat` role in `configFile` > `chatModel` setting > provider default (`deepseek-flash` with automatic `deepseek-chat` fallback on model errors); API key read fresh from `winc/getSecret` per request.
- **Context & slash commands**: `Attach selection` (or selection menu command) attaches the editor selection (or whole file) as context; slash commands `/explain`, `/fix`, `/test`, `/doc`, `/refactor`, `/clear`; context is included in the request but kept out of the visible bubble.
- **Apply code** button on replies containing code blocks: extracts the first code block and replaces the attached selection range (or current editor selection/caret via `winc/getEditor` + `winc/applyEdit`), with confirmation/error feedback and undo support.
- **Conversation history**: up to 20 conversations persisted locally as JSON (max 60 messages per conversation), with `History` switcher, `New` and `Clear` controls; `WINC_COMPLETE_CHAT_HISTORY` overrides the history file location.

## 0.2.0

### Continue-style autocomplete (P1)
- **Cross-file context**: recently edited ranges in the current file, open tabs, workspace-bounded import resolution (Python / Rust / JS-TS / C-C++ quoted includes) and BM25-ranked snippets with prefix matching while typing.
- **LSP context**: uses Winc's attached language servers (`winc/lspServers` / `winc/lspRequest`) to prefetch `typeDefinition`, `definition` and `hover` for the symbol at the cursor (receiver-aware on member access), with UTF-16/UTF-8/UTF-32 position encoding and cached definition snippets.
- **KV-cache-friendly pinned context header** (per 16-line bucket / epoch / budget, 45s TTL); multi-file prompt injection for Qwen (`<|file_sep|>`), Codestral (`+++++ path`) and StarCoder (`<file_sep>`) templates; native providers get the header prepended to the prefix.
- **Continue-style config file**: optional `configFile` setting pointing to a JSON file with `models` + `roles`; the `autocomplete` role overrides provider, model, base URL, template and (declared) secret key name; watched via `winc/watchFiles` and reloaded on change.
- **Completion cache** (LRU) for repeated contexts, surfaced as `local` hits in the status bar tooltip; larger context budgets (cross-file chars: 1536 / 4096 / 8192).
- **`.winc-completeignore`** (gitignore syntax) in the workspace root excludes files from context and completions, with hot reload; sensitive-file rules still apply everywhere.
- **Postprocessing**: multi-line completions drop trailing incomplete lines (operators / lone keywords / unterminated delimiters).
- **Accepted suggestion insertion** no longer immediately triggers another completion.

## 0.1.0

- Initial P0 preview: Winc code plugin (`dev.winc-complete`) with inline FIM completion.
- Providers: DeepSeek FIM, Codestral, Ollama local, custom OpenAI-compatible `/completions`.
- Continue-derived FIM templates: qwen-coder, deepseek, codestral, starcoder, codellama, codegemma, granite4, seed-coder, hole-filler.
- Debounced triggering with fast triggers, manual trigger (`Alt+\`), pause toggle (`Alt+Shift+I`), LSP completion popup yielding, ghost-text prefix following.
- Settings, keychain API keys via `winc/getSecret`, status bar states with error cooldowns, basic sensitive-file protection.
- Prefix/suffix context budgets with 32-line aligned prefix windows and preserved top-of-file imports; suffix-overlap and delimiter-balance postprocessing.
