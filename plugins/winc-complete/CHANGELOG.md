# Changelog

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
