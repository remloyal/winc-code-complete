# Winc Complete

模型驱动的 Fill-in-the-Middle（FIM）行内代码补全插件，适用于 [Winc](https://github.com/DEEIX-AI/Winc)（`>= 0.4.0`）。

[English](./README.md)

> 开发预览（`remloyal.winc-complete`，v0.0.20）：FIM 补全 + Continue 风格对话面板 + 内置工具调用 Agent + 可选外部 ACP Agent 后端，支持 Anthropic Claude、自动上下文、自定义斜杠命令、glob 作用域规则、历史搜索、会话内消息搜索、分类完整的页面内非密钥设置、动态模型列表、连接测试、Agent 网页抓取与任务清单及后台终端命令、删除/移动/编辑器命令工具、多文件 `apply_patch`、语义检索 `search_codebase`、多模态图片输入、自定义网关 FIM 回退、对话压缩与 Markdown/JSON/HTML 导出、MCP 工具与提示词（stdio、Streamable HTTP、旧版 SSE；resources/prompts/OAuth）、全局始终允许工具、LSP 驱动的 `@symbol:` 解析、`@file:` 行范围与 `@prompt:`/`@codebase`/`@terminal`/`@clipboard` 上下文、`@` 提及候选、每条回复的 Token/费用/缓存明细、上下文窗口提示与历史预算裁剪、逐块撤销/重做、多候选补全循环、Next Edit、`/help` 命令面板、置顶/分支/导入历史、格式化提供者，以及 ACP 终端/模式/配置选项、终端交互登录、会话标题同步、右上角 `+` 会话菜单（Provider 配置、认证状态/退出登录、配额、会话选项、归档/查看归档会话）、MCP 转发与用量更新、默认 Agent 并行子代理（支持工作区/MCP 工具、角色与模型覆盖）、ACP 逐工具 MCP 过滤与 MCP OAuth 重新授权。

## 功能

- 通过 Winc 原生 `winc/setGhostText` 显示行内幽灵补全（`Tab` 接受，`Esc` 取消）。按 `Ctrl+Space` 还会把最多 4 个已获取候选（首选当前幽灵建议）作为补全列表候选项（`winc/completion`）显示；自动触发返回空列表，避免与幽灵文本竞争。
- 提供方：**DeepSeek** FIM（`api.deepseek.com/beta`，默认 `deepseek-flash`）、**Codestral**（`api.mistral.ai/v1/fim/completions`，默认 `codestral-latest`）、**Ollama** 本地（`/api/generate`，默认 `qwen2.5-coder:7b`）、**自定义** OpenAI 兼容 `/completions` 端点。
- 自定义端点支持参考 Continue 的 FIM 模板：`qwen-coder`、`deepseek`、`codestral`、`starcoder`、`codellama`、`codegemma`、`granite4`、`seed-coder`、`hole-filler`（`auto` 按模型名自动匹配），并支持多文件上下文注入（Qwen `<|file_sep|>`、Codestral `+++++ path`、StarCoder `<file_sep>`）。
- 语义检索与补全增强：配置 `embeddingModel`（及可选 `embeddingBaseUrl`）可把语义 Top 块追加到 FIM 上下文；`terminalContext` 追加最近已批准的终端输出，可选 `clipboardContext`（默认关闭）追加清理后的剪贴板文本（`// Clipboard:`，2000 字符）。后处理会去除 FIM 哨兵/占位符与 Markdown 围栏，压缩重复尾行/段落和尾部空行。`candidates`（1–4）请求多个补全候选，用 `Alt+]` / `Alt+[` 循环切换；`Alt+N`（Next Edit）让对话模型针对光标处给出单个补丁，经 `winc/writeFile` 暂存并通过差异视图确认/撤销。`winc/completion` 启用 `transform: true`，过滤与当前幽灵建议 `insertText` 重复的 LSP 项。
- 仅提供 chat 接口的自定义网关（无旧版 `/completions`，如 Magpie）：当 `{base}/completions` 返回 404/405/501 或 HTML 页面时，自动回退到 `{base}/chat/completions`，以“续写光标处代码”的提示词（文件路径、跨文件上下文、光标前后代码）请求并流式读取 `delta.content`（忽略推理内容）；Base URL 直接填 `/chat/completions` 也会走该路径。
- **跨文件上下文**：最近编辑区间、打开标签、工作区内的 imports 解析（Python / Rust / JS-TS / 引号 include）、BM25 检索片段，以及来自 Winc 已挂载语言服务器的 **LSP 定义 / hover** 与光标附近的 **LSP 诊断**；组装为 KV cache 友好的固定头部（16 行分桶 / 45 秒 TTL）。三档上下文预算（`compact` / `balanced` / `large`）。
- **Continue 风格模型配置**：`configFile` 指向带 `models` 与 `roles` 的 JSON 文件；`autocomplete` 角色可覆盖提供方、模型、Base URL、模板以及声明的密钥名（`deepseekApiKey` / `codestralApiKey` / `customApiKey`）。文件被监听并在变更时重载。
- 补全缓存（LRU），状态栏 tooltip 中以 `local` 显示本地命中次数。
- 防抖触发（快速触发更灵敏，`Alt+\` 手动触发）；文档挂载 LSP 时对 `.`/`:`/`->`/标识符前缀避让，把 Tab 让给 LSP 弹窗；敏感文件不触发补全，并支持 `.winc-completeignore`（gitignore 语法）。
- API Key 存入系统凭据库（Winc `secret` 设置，经 `winc/getSecret` 读取）。

## 使用

1. 在 Winc 中加载插件：**设置 → 插件 → Add Plugin → Load Development Plugin**，选择 `plugins/winc-complete`（需先让 `.winc-bin/` 里有构建好的二进制）。
2. 批准权限（`file`、`edit`、运行 `.winc-bin/winc-complete` 的 `process`，以及编辑器命令/终端功能所需的 `commands` 与 `terminals`）。从旧版本升级会改变激活签名，Winc 会要求重新批准插件。
3. 打开对话面板的 **齿轮** 设置，在分类卡片中配置所有非密钥选项（服务提供方、模型、FIM、嵌入、Agent、规则）。API Key 是唯一仍显示在 **设置 → 插件 → Winc Complete** 的设置（Winc 协议不支持从面板写入凭据库）。

## 对话面板（P2）

- 通过 **`Ctrl+Alt+C`**、标签栏的 **`Winc Complete 对话`** 按钮，或右键选中代码 → **添加到 Winc Complete 对话** 打开。
- 选区快捷操作：右键选中代码 → **Winc Complete：解释所选代码** 或 **Winc Complete：修复所选代码**，会打开面板、附加选区并立即发送 `/explain` 或 `/fix`。在不支持 `winc/showPage` 的 Winc 版本（0.4.0，协议 revision 47）上，仍会附加选区并生成回复，并通过通知提示你用标签栏的对话按钮打开面板。
- `Enter` 发送（`Shift+Enter` 换行），点击 **停止** 中止正在生成的回复（保留已生成部分）。
- 斜杠命令：`/explain`、`/fix`、`/test`、`/doc`、`/refactor`（作用于附加的代码上下文）、`/export md|html`、`/compact`（本地压缩较早对话，保留最近 2 轮用户消息）、`/clear`（清空当前会话，不调用模型）。也支持 `.winc-complete/commands/*.md` 中的工作区自定义命令与 MCP 提示词 `/mcp:<server>:<name>`（见下文）。
- **长对话压缩**：`/compact`（或当会话超过 40 条消息或 8 万字符时自动触发，保留最近 4 轮用户消息）会把较早消息替换为“较早用户请求 + 使用过的工具”的本地摘要。摘要显示为 **历史摘要** 卡片、随历史持久化，并在后续 Chat/Agent 请求中作为 system 消息注入。
- **导出**：顶部导出图标可把当前对话保存为 Markdown（`winc-complete-chat-<slug>-<timestamp>.md`）；`/export html`（或 `/export md`）可把当前对话导出为自包含、已转义的 HTML 文档（亮/暗主题、标题、代码块、工具调用、Token 行、Goal 状态）或 Markdown。Markdown/HTML/JSON 导出在存在目标时都会包含持久化目标内容、阶段、轮次进度与阻塞原因，并把自动续跑提示标为 `Goal round N`。历史视图提供 **导出全部（Markdown）**、**导出 JSON** 与 **导出全部（HTML）**（`winc-complete-history-<timestamp>.md/.json/.html`）。文件通过 Winc 的 `winc/writeFile` + `winc/keepChanges` 写入工作区根目录。
- **附加选区** 把当前编辑器选区（无选区时为整个文件）加入上下文；输入框上方会显示上下文标签，点 `×` 可移除。`autoContext` 开启（默认）时，未手动附加上下文直接发送消息会自动附带当前选区（或当前文件）；敏感文件与 `.winc-completeignore` 命中的文件会跳过。
- **附加打开文件** 把当前打开的所有编辑器文件加入上下文（最多 6 个，每个截断到 1.2 万字符）。消息文本里写 `@file:路径`（或 `@路径/文件`）会把对应工作区文件加入上下文；加上 1 起始的行范围 `@file:路径:10-20` 或单行 `@file:路径:7` 可只引用对应行（超出文件末尾会自动截断，非法范围会显示提示）。`@symbol:名称` 在活动文件挂载了语言服务器时会通过 `textDocument/documentSymbol` 提取完整符号源码（含嵌套成员）作为上下文，未挂载 LSP 或未找到时回退到工作区 grep 匹配行。点击输入框工具栏的图片按钮（经 `winc/chooseFile`）或写 `@image:路径` 可附加 png/jpg/gif/webp 图片（≤5 MB、每条消息最多 4 张），以 OpenAI `image_url` 或 Anthropic base64 image block 发送给支持视觉的模型。`@codebase` 对缓存的工作区嵌入索引做语义检索（配置 `embeddingModel`，可选 `embeddingBaseUrl`），`@terminal` 附加最近命令输出或通过输入框终端按钮打开的 Winc 终端实时输出，`@clipboard` 读取系统剪贴板（最多 2 万字符），`@prompt:名称` 附加 `.winc-complete/prompts/<名称>.md` 或显式工作区 `.md` 路径中的可复用提示词文件。
- 每条用户消息有 **编辑** 按钮（把文本载回输入框，并从该消息起截断历史以便重发）；Goal 自动续跑提示渲染为不可编辑的弱化 `目标第 N 轮 — 自动续跑` 行，不提供编辑/置顶/分支按钮。每条普通助手回复有 **重试** 按钮，可从该回复重新生成。
- 输入 `@` 时输入框上方显示提及候选卡片：内置引用（`@file:`、`@symbol:`、`@image:`、`@prompt:`、`@codebase`、`@terminal`、`@clipboard`）、`.winc-complete/prompts/*.md` 提示词文件以及工作区文件（遵守 gitignore、过滤敏感文件、最多 50 个）；点击候选即可插入草稿。
- **历史** 视图支持搜索（按标题或消息内容实时过滤）、**重命名**（经 Winc 输入框）、两步 **删除**（删除 → 确认删除）、会话/消息 **置顶**（置顶会话排在前面，置顶消息显示在 **置顶消息** 卡片中）以及 **导入 JSON**（经 `winc/chooseFile`）。任意非工具消息可通过 **分支** 从该处创建新对话。每条助手回复下方会显示该次请求的 Token 明细（`Token：输入 N / 输出 M · 缓存命中 H / 未命中 X`）及估算费用（可通过 `<工作区>/.winc-complete/pricing.json` 覆盖价格），随历史持久化并包含在 Markdown/JSON 导出中；输入区底部显示累计 Token/费用与上下文窗口提示（`上下文：12.3k / 128k tokens（10%）`）。输入 `/` 打开命令面板，`/help` 显示命令与引用语法卡片。
- 包含代码块的回复下方会出现 **应用代码** 按钮，把首个代码块替换到附加时的选区（或当前编辑器选区/光标处），作为一个撤销单元（`Ctrl+Z` 可撤销）。
- 普通助手回复之后会出现 **重新生成** 按钮：移除这条回复，并用相同历史（附加的上下文若仍在则一并复用）重新请求模型；Chat 与 Agent 模式均可用。
- **项目规则**：可设置 `rulesFile` 指向 Markdown 规则文件；留空时自动加载工作区根目录的 `AGENTS.md`、`.winc-complete/rules.md` 以及 `.winc-complete/rules/*.md`。规则会附加到每轮 Chat / Agent 的系统提示词后（上限 6000 字符）。规则文件可用 frontmatter `globs` 限定仅对匹配的当前文件生效（见下文）。
- **新对话** 新建会话，**历史** 查看本地保存的会话（最多 20 条），**清空** 清空当前会话。
- 对话模型优先级：`configFile` 中的 `chat` 角色（`roles: ["chat"]`，支持 `provider`/`model`/`baseUrl`（或 Continue 的 `apiBase`）/`apiKey`）> `chatModel` 设置 > 提供方默认模型。DeepSeek 默认 `deepseek-flash`，遇到模型错误会自动回退 `deepseek-chat`。

### 面板布局与页面内设置

- 顶部为紧凑 **＋** 菜单和图标按钮：**搜索**（搜索当前对话）、**历史**（会话列表）、**齿轮**（页面内设置）、**删除**（清空当前对话），下方显示当前模型名。**＋** 菜单提供紧凑的 **Agent 后端** 分组：**默认 Agent（rig-agent）** 以及 **选择 ACP Agent…**（弹出 Winc 选择器列出全部 ACP 预设，不再把 16 个预设全部铺在菜单里，当前后端标记 `当前`）；选择 ACP 项会保存后端/预设覆盖并新建 Agent 对话。当前为 ACP 后端时还包括新建 ACP 对话、刷新/加载/恢复会话、关闭/删除当前会话与登录认证。搜索图标会打开消息过滤输入框，按内容与工具调用名称/参数筛选当前消息，并显示 `显示 N 条匹配“关键词”的消息。` / `没有匹配“关键词”的消息。`。
- 输入区由已附加的上下文标签、多行输入框（占位符内显示简洁用法提示）和两行紧凑工具栏组成：次行放 ACP 控件或 **模型下拉**（`quick_model`，按服务分组显示 `显示名称 · 模型 ID`，末尾 **管理模型…**）、**推理等级下拉**（`推理：默认` + 当前模型配置的档位；发送 `reasoning_effort`/`think`/`output_config.effort`）、审批策略下拉（`每次询问` / `自动编辑` / `全部允许`）；主行放 **＋**（附加选区/文件）、**文件**（附加打开文件）、图片/终端附件、**`模式：Chat/Agent/Plan/Goal` 按钮**（点击打开紧凑的 **工作模式** 选择菜单，直接选择 Chat/Agent/Plan/Goal 并高亮当前模式；ACP 后端仅列出 Chat/Agent；切换会重置 ACP 会话）、可选 **重新生成** 与 **发送/停止**。之前常驻输入框上方的提示条已移除；输入框占位符首行保留简洁提示。
- **历史** 视图改为会话卡片：标题、最后一条消息摘要、相对时间（`刚刚`、`8 个月前` 等）、重命名/删除按钮、实时搜索以及“更多（N）”分页（首屏 8 条，每次再加载 20 条）。
- 点击 **齿轮** 打开分页签的页面内设置：**模型与服务**（参考 deepseek-harness 的服务卡片：添加/删除/设为当前服务、服务名称、服务类型、API 地址、对话模型与 FIM 补全模型下拉、模型列表行——模型 ID、显示名称、上下文窗口、最大输出 Token、输入类型（文本/图片复选框）、推理等级开关与档位行（档位下拉 + 可编辑 API 参数值 + 删除，支持添加档位）以及支持的参数字段，**添加模型**、**获取可用模型**（请求 `/models` 或 `/api/tags` 后弹出待选模型悬浮弹窗（可搜索、全选/清空、复选框默认勾选当前已有模型，点**更新列表**用勾选的模型替换服务商模型列表，并从 `/models` 响应回填显示名称、上下文窗口、最大输出 Token、文本/图片输入支持、推理等级与支持的参数）），以及配置文件、**测试连接**、API Key 状态与指引）、**行内补全**（FIM 模板、上下文大小、多行、防抖、候选数、禁用语言、终端/剪贴板上下文，以及嵌入检索：`embeddingModel` / `embeddingBaseUrl`）、**Agent 与上下文**（Agent 后端、ACP 预设/命令/启动前命令、路由配置、审批策略、始终允许的工具、`autoContext`、`autoTitle`、MCP 服务器开关/状态/工具数与 **刷新 MCP**/**编辑 mcp.json**、上下文窗口覆盖，以及项目规则 `rulesFile`）、**诊断**（日志文件路径、最近日志查看、**刷新日志**/**清空日志文件**）。当前选中的服务决定 Chat、Agent 与 FIM 使用哪套提供方/地址/模型/上下文窗口。**保存** 写入 `%APPDATA%\winc-complete\panel-settings.json`（可用 `WINC_COMPLETE_PANEL_SETTINGS` 覆盖路径）；**恢复默认** 删除该文件；**取消** 丢弃草稿。API Key 不会写入该文件，仍按提供方类型保存在 Winc 系统凭据库（自定义服务共享 `customApiKey`；Winc 插件设置页只显示四个 API Key 字段）。
- **测试连接** 会使用表单中当前填写的值（包括尚未保存的修改）以及从 Winc 凭据库读取的 API Key 发送一次最小对话请求（`max_tokens: 1`，内容 `ping`）。成功时显示 `连接成功：HTTP 200 · model … · N ms`；失败时用红色文字显示原因（缺少 API Key、Base URL/模型为空、URL 无效、网络/超时错误，或 HTTP 状态码 + 服务端错误信息，并对 401/403、404、429 给出提示）。修改任意设置字段或关闭页面后结果会清除。

### 自定义斜杠命令与作用域规则

- 在 `.winc-complete/commands/<名称>.md` 放置 Markdown 文件即可定义 `/名称`。可选 frontmatter 写 `description:`，正文可使用 `$ARGUMENTS`（替换为命令后的参数）；没有占位符时参数会追加在末尾。内置命令优先级更高；自定义命令名会显示在空对话提示和输入框占位符中。
- `.winc-complete/rules/*.md`（或显式 `rulesFile`）可用 frontmatter 限定作用域：

```markdown
---
globs: ["src/**/*.rs", "tests/**"]
---
每个新函数都补充对应测试。
```

`globs` 支持 JSON 数组、逗号分隔或 YAML `- pattern` 列表；`always: true` 则忽略 glob 限制。只有当前编辑器文件的工作区相对路径匹配时才会注入该规则，匹配的多个文件会合并成一个规则块。

## Agent 模式（P3）

点击输入区的 **`模式：Chat`** 按钮打开 **工作模式** 菜单并选择 **Agent**。Agent 模式下模型可以调用工具（需要支持工具调用的模型，如 `deepseek-chat`/`deepseek-flash`）：

默认 Chat 与 Agent 回合由 **rig-agent** 循环编排（`AgentRun`），而模型 HTTP/流式传输、工具执行、审批、MCP、暂存写入、上下文与历史仍由插件引擎负责。外部 ACP 会话（`agentBackend=acp`）不受影响。Agent 回合没有固定的模型/工具步骤上限：会一直执行直到模型给出最终回答或你点击停止。

**模式**：点击模式按钮打开 **工作模式** 选择菜单（`mode_menu`），直接选择 Chat、Agent、Plan 或 Goal（当前模式高亮；ACP 后端仅提供 Chat 与 Agent）。模式按标签页保存（`work_mode`，兼容旧 `agent_mode` 布尔状态迁移）。
- **Plan**（`/plan`、`/plan off`、`/plan <message>`）：默认 Agent 后端的只读规划模式。只暴露读取/搜索/LSP/抓取/todo 工具和 `exit_plan_mode`，写文件、运行命令、MCP 与委派均不可用。模型通过 `exit_plan_mode` 提交完整 markdown 计划，在 **计划审阅** 卡片中提供 **批准并执行**（切换到 Agent 模式并用 Agent 工具继续执行）或 **继续规划**（把计划退回修订）。待审阅计划随对话持久化（`pending_plan_review`），插件重启后会恢复卡片与 Plan 模式，**批准并执行** 和 **继续规划** 都能正确恢复回合；停止或回合失败会清除待审阅计划。
- **Goal**（`/goal <目标>`、`/goal` 状态、`/goal edit <目标>`、`/goal pause`、`/goal resume`、`/goal clear`，可选 `/goal max <轮数>` / `/goal max off`）：每个对话一个持久化目标（`Conversation.goal`，默认不限制自动续跑轮数；需要时可用 `/goal max N` 设置可选上限）。顶部 **目标** 卡片显示目标内容、阶段（进行中/已暂停/已阻塞/已完成）、轮次进度以及暂停/继续/清除按钮。Goal 模式增加 `update_goal` 工具（`complete` 或带原因的 `block`），每轮成功完成后自动以 `Goal round N — …`（设置上限时为 `N/M`）提示续跑，直到目标完成/阻塞、达到可选的轮次上限，或用户暂停/停止/切换模式。续跑提示带 `goal_round` 标记，渲染为不可编辑的弱化行（`目标第 N 轮 — 自动续跑`）。安全的 `/goal` 控制命令（状态、`pause`、`resume`、`clear`、`max`、`edit`）在流式生成或等待审批/审阅期间也会直接处理，不会启动新请求。停止或回合失败会将进行中的目标暂停；切离 Goal 模式保留目标但停止自动续跑。路由建议仅在 Agent 模式下触发。

| 工具 | 审批 | 说明 |
| --- | --- | --- |
| `read_file` | 自动 | 读取带行号的文本（可选 `start_line`/`end_line`）；优先读取编辑器中的未保存内容 |
| `list_dir` | 自动 | 列出工作区目录 |
| `grep_search` | 自动 | 在工作区文件中按子串搜索（`path`、`case_sensitive`） |
| `file_glob` | 自动 | 按 glob 查找文件（`**/*.rs`） |
| `edit_file` | **需批准** | 将唯一的 `old_string` 替换为 `new_string`（支持 `replace_all`） |
| `create_file` | **需批准** | 新建文件（已存在则失败） |
| `run_command` | **需批准** | 在工作区根目录运行 shell 命令（`winc/run`，超时 1–120 秒） |
| `run_background_command` | **需批准** | 在 Winc 终端中启动长驻命令（`winc/openTerminal`，`cwd` 限制在工作区内）；返回终端 id 供 `read_terminal_output` 读取 |
| `read_terminal_output` | 自动 | 读取已跟踪后台终端的输出（`id` 省略为最近一个，`limit` 默认 8000，范围 100–20000；附截断标记与退出状态） |
| `apply_patch` | **需批准** | 应用 `*** Begin Patch` 补丁，可包含多个 `*** Update File:` / `*** Add File:` / `*** Delete File:` / `*** Move to:` 段（最多 20 个文件；更新/新增按序暂存；删除移入回收站/废纸篓，移动记录到审阅卡片可查看 Diff 并撤销；拒绝编辑器打开的目标及重复/别名路径） |
| `get_diagnostics` | 自动 | 读取已打开文件或当前编辑器的语言服务器诊断（错误/警告） |
| `get_symbols` | 自动 | 列出已打开文件或当前编辑器的符号及行号 |
| `find_references` | 自动 | 按 1 起始的行/列查找语言服务器引用 |
| `fetch_url` | **需批准** | GET 一个 `http(s)` 地址（20 秒超时、≤512 KB、HTML 转为文本、输出 ≤2 万字符）；屏蔽云元数据主机 |
| `update_todo` | 自动 | 替换面板顶部 Todo 卡片中的任务清单（`pending` / `in_progress` / `completed`） |
| `delete_file` | **始终需批准** | 删除工作区内的单个文件（移入系统回收站/废纸篓，回收站不可用时安全失败；文件在 Winc 编辑器中打开时拒绝删除；删除前读取并记录原内容到暂存审阅卡片，撤销时恢复；即使 `approvalPolicy=auto` 也会确认，审批卡显示文件大小及编辑器打开警告） |
| `move_file` | **始终需批准** | 移动/重命名工作区内的文件（`path`、`to`、可选 `overwrite`；源/目标在 Winc 编辑器中打开时拒绝；在审阅卡片中记录为 Moved 条目并备份源/目标内容，撤销同时恢复两边；即使 `approvalPolicy=auto` 也会确认） |
| `run_editor_command` | **需批准** | 经 `winc/runCommand` 运行允许的 Winc 编辑器命令 |
| `send_editor_keys` | **需批准** | 经 `winc/sendKeys` 发送 Vim 按键序列（需开启 Winc Vim 模式） |
| `search_codebase` | 自动 | 使用嵌入索引对工作区片段做语义检索；未配置 `embeddingModel` 时回退文本搜索 |

- 写文件/运行命令前会弹出审批卡片，显示可读预览（编辑为旧/新内容片段、新建为内容预览、命令为命令行与超时）；可选 **允许一次**、**总是允许**（把该工具保存到全局 `alwaysAllowTools` 覆盖列表，新对话同样自动允许）或 **拒绝**。被拒绝的调用会告知模型且不会重试。
- `run_background_command` 启动的后台终端会显示在对话顶部的 **后台命令** 卡片中，列出 `#id 命令` 及 **显示** / **终止** / **关闭** 按钮（对应 `winc/showTerminal` / `winc/killTerminal` / `winc/closeTerminal`）；点击 **关闭** 后会从跟踪列表移除。`winc/terminalExited` 会在行尾显示退出/信号状态（如 `(exit 0)`）；新建/清空/切换模式、对话或工作区时会自动关闭已跟踪终端并清理状态。
- **默认 Agent 子代理**：`spawn_subagent` 在独立上下文中运行（默认只读工具 `read_file`/`list_dir`/`grep_search`/`file_glob`）。同一模型批次中的多个 `spawn_subagent` 调用可并行执行；可选 `role` 选择内置角色提示词（默认 `explorer`，另有 `reviewer`、`tester`、`implementer`、`planner`；未知角色追加 `Act as <role>.`），`model` 覆盖子代理模型 ID，`session` 续接按名称持久化的子代理会话（保存在对话的 `subagent_sessions` 中）。可选 `mode: "workspace"` 增加 `edit_file`/`create_file`（经 `winc/writeFile` 暂存并进入审阅卡片）、`delete_file`/`move_file`（回收站/编辑器保护，记录 Deleted/Moved 审阅条目）以及已启用 MCP 工具快照；工作区模式由父级一次审批卡片确认（`approvalPolicy=auto`/总是允许时跳过），写入/删除/移动通过插件引擎作用到父级审阅状态。任务在 **子代理** 卡片中显示状态、角色/模式/模型标签、进度步骤、可展开详情（参数/输出）与运行中的 **取消** 按钮；点击停止会中止运行中的子代理，子代理卡片随对话跨标签/重启恢复。
- **审批策略**（`approvalPolicy` 设置）：`ask` 每次询问（默认）；`edits` 自动允许 `edit_file` 与 `create_file`，`run_command` 仍需审批；`auto` 自动允许全部工具（含运行命令）。策略放行的调用不会弹出审批卡片；仍需审批的调用照常显示卡片，「总是允许」与「拒绝」继续生效。
- 文件写入经 `winc/writeFile` 由 Winc 暂存；修改/新增文件以及删除/移动文件会显示在审阅卡片中，每个文件有 **差异** 按钮（`winc/showDiff`，查看修改前/后文本）、**保留修改** / **撤销修改**（`winc/keepChanges` / `winc/rejectChanges`；Deleted/Moved 条目先在本机恢复文件，再用 `winc/keepChanges` 收敛基线）、逐文件 **撤销** 按钮（`edit_undo_file:<i>`，只恢复该文件）以及修改/新增条目的逐块 **撤销此块** 按钮。撤销某块会用其余修改重建暂存文件并重新写入（差异视图同步更新）；撤销最后一块时会用 `winc/rejectChanges` 取消该文件暂存（新建文件则被丢弃）。恢复/删除操作严格限制在工作区内，拒绝 `.git` 组件和符号链接，不会删除目录或读取失败的文件。 删除/移动会记录为 Deleted/Moved 审阅条目；删除移入系统回收站/废纸篓，删除/移动会拒绝当前在 Winc 编辑器中打开的文件以避免稍后保存又重建文件；apply_patch 拒绝重复/别名路径，部分失败时保持审阅条目与磁盘一致。
- 工具操作会像工作日志一样分组折叠：每批工具调用显示为一行操作摘要（如 `已查阅 2 项，已执行 1 条命令，已修改 1 个文件 · 12 秒`）并提供 **展开/收起**。含未完成调用（包括等待审批）的批次会自动展开，全部完成后自动折叠。展开批次后显示紧凑工具行，点击 **详情/收起** 展开格式化参数和折叠的工具结果（按 Winc 节点上限分块、超长截断并提示、带可点击路径链接）；展开后的详情内容在固定高度的滚动区域内滚动，展开分组/详情/思考时还会通过 `winc/reveal` 把对应标题定位回视口，标题与 **详情/收起** 始终保留在上方，不会被长内容顶走。已配对工具的独立结果消息不再重复显示，孤立结果折叠在 **详情** 中，搜索命中的结果会自动展开，工具结果图片保持可见。调用过工具的回合重新生成时会移除整段旧工具批次并以用户消息结尾重发；报错后 **重新生成** 按钮可重试失败的那条消息。停止会取消后台工具任务（并行读取、抓取、子代理、MCP、代码库搜索），已停止回合的迟到结果会被忽略。
- **模型思考记录**：OpenAI 兼容（`reasoning_content`/`reasoning`）、Ollama（`thinking`）、Anthropic（`thinking`/`thinking_delta`）的推理内容会实时显示在可折叠的 **思考中…** 行，并随消息完整持久化为 **思考** 折叠块（单行预览，展开在固定高度滚动盒中）。对齐 DSH/ZCode 行为，不设字符/字节固定上限，完整保存推理内容（实际长度由模型输出上限决定，旧消息靠历史裁剪/上下文压缩清理）；展开思考最多渲染 2000 个文本分块（低于 Winc 4096 节点上限）。推理内容仅用于展示，不会回传给模型。工具批次耗时显示在操作摘要中，最终回复标题显示 `已工作 12 秒` / `Worked 12s`（不足整秒向上取整，如 1500 ms → `2 秒`）。
- 路径限制在工作区内；内置敏感文件与 `.winc-completeignore` 对读写都生效。
- 当 Agent 使用 `update_todo`（或 ACP Agent 发送 `plan` 更新）时，面板顶部会显示 **待办** 卡片：进度（`1/3`）、`✓` / `◐` / `○` 状态标记以及 **清除** 按钮；新建/清空/切换对话或模式时重置。
- `fetch_url` 会弹出审批卡片并显示 `GET <url>`；批准后抓取页面/API 文本返回给模型（不要在 URL 中放密钥）。HTML 脚本与样式会被剔除，输出会截断。
- **本地斜杠命令面板**：内置命令与自定义 `.winc-complete/commands` 命令支持 `:` 命名空间、存在父命令时的连字符家族分组、`argument-hint` / `argumentHint` frontmatter、可枚举参数提示（`a|b|c`）、`<path>`/`<file>` 参数的工作区文件补全，以及 `arguments` / `argumentSchema` frontmatter schema（`name`、`name=opt1|opt2`、`name=<path>`、`name=<text>`）；点击下一级选项（`slash_arg:<command>:<index>`）会替换当前未完成的参数片段并插入完整参数（不自动发送）。斜杠面板键盘导航（上/下/Tab/Enter/Escape）与分组后的条目顺序保持一致。
- **MCP 提示词**：若已连接的 MCP 服务器声明 `prompts`，输入 `/` 会出现 `/mcp:<server>:<name>`（`/help` 中也会列出）。发送 `/mcp:<server>:<name> [key=value ...] [extra text]` 会调用 `prompts/get`，把渲染后的提示词文本作为用户消息发送（支持带引号的 `key=value`、单参数简写，并校验必填参数；缺参数时保留草稿并显示提示）。
- **MCP 状态与热刷新**：**Agent 与上下文**设置页显示已连接服务器及工具/提示词数量，并提供 **刷新 MCP** 按钮；`.winc-complete/mcp.json` 与 `.mcp.json` 也通过 `winc/watchFiles` 监视，修改后经 `winc/filesChanged` 自动重连。**MCP 资源与提示词** 浏览卡片会加载 `resources/list`、`resources/templates/list` 与 `prompts/list`（支持刷新、按服务器筛选，资源/提示词每类最多 40 条、模板最多 30 条），支持读取列表资源、资源模板或自定义/模板 URI，解码图片资源用于预览并 **附加到对话**，点击带参数的提示词会打开内联参数表单（校验必填参数后插入带引号的 `/mcp:<server>:<name> key=value … ` 命令），并在读取资源时通过 `resources/subscribe` 订阅 `notifications/resources/updated` 自动刷新。下方 **MCP 服务器控制** 提供逐工具启用/禁用开关（持久化到 `mcpDisabledTools`；对默认 Agent 无需重连即可生效，并通过过滤后的 stdio 代理服务器与内置 MCP 过滤同样作用于 ACP/委派会话）以及 OAuth 服务器的授权状态、**重新授权**（清除缓存 token、显示 **正在授权…** 并重连/重新发起 OAuth）与 **清除认证** 操作。
- **MCP 工具**：可在工作区根目录的 `.winc-complete/mcp.json`（或 `.mcp.json`）配置 stdio 服务器（`command`/`args`/`env`）、Streamable HTTP 服务器（`url`/`serverUrl`，可选 `headers` 与 `type: "http"`）或旧版 HTTP+SSE 服务器（`type: "sse"`）：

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

  工作区加载时插件会连接各服务器，执行 `initialize` 与 `tools/list`，并把工具以 `mcp__<server>__<tool>` 的名称和输入 schema 暴露给默认 Agent（rig-agent）。声明了 resources/prompts 能力的服务器还会额外暴露合成工具 `mcp__<server>__list_resources` / `read_resource` / `list_prompts` / `get_prompt`。每次 MCP 工具调用都需要审批（卡片显示 `mcp <server>/<tool>` 与参数），调用超时 30 秒，结果返回给模型。HTTP 服务器使用 Streamable HTTP（JSON-RPC POST、`application/json` 或 `text/event-stream` 响应、`Mcp-Session-Id` 与 `MCP-Protocol-Version` 请求头）；`type: "sse"` 使用旧版 HTTP+SSE 握手（GET 流 `endpoint` 事件 + POST 端点）。服务器主动发起的 `ping`/`roots/list` 请求会收到应答，`tools/list_changed`/`resources/list_changed` 通知会触发重连与工具刷新，连接断开导致的调用错误会自动重连。`auth: "oauth"`（或 `oauth: true` / `oauth` 对象，支持 `clientId`、`clientSecret`、`authorizationUrl`、`tokenUrl`、`registrationUrl`、`scopes`、`redirectPort`）启用 OAuth 2.1 发现、动态客户端注册、PKCE S256、本地回调与 token 刷新；token 缓存在 `%APPDATA%/winc-complete/mcp-tokens.json`（可用 `WINC_COMPLETE_MCP_TOKENS` 覆盖）。在 MCP 控制中点击 **重新授权** 会清除缓存 token 并重新发起 OAuth；服务器存在被禁用工具且转发给 ACP 时会由 stdio `--mcp-proxy` 过滤器包装（禁用工具从 `tools/list` 隐藏并在 `tools/call` 拒绝），内置 `winc` 服务器也应用同一禁用列表。切换工作区或退出 Winc 时会停止连接。
- 每轮没有固定的模型步骤上限；**停止** 会取消整轮、待审批以及后台工具任务。
- 为允许已批准的 `run_command` 通过 `winc/run` 执行，插件新增了广泛的 `process` 权限；命令只有在您批准后才会执行。

## 外部 ACP Agent（v0.0.2）

将 `agentBackend` 设为 `acp` 后，Agent 模式会通过外部 [Agent Client Protocol](https://agentclientprotocol.com) v1 Agent 运行，而不是 rig-agent 循环（Chat 模式与 FIM 补全不变）。面板顶部会显示 `ACP · <agent>`。

- 用 `acpAgent` 选择预设（兼容注册表 id/别名，如 `pi-acp`、`opencode-v2`、`kimi-code`、`antigravity-acp`、`github-copilot-cli`、`mi-agent`）：`claude`（`npx -y @agentclientprotocol/claude-agent-acp`）、`codex`（`npx -y @agentclientprotocol/codex-acp`）、`gemini`、`copilot`、`cursor`、`opencode`、`pi`、`cline`、`qwen`、`kimi`、`goose`、`amp`、`auggie`、`kilo`、`antigravity`、`mi`（`mi acp`，来自 miyu-agent/mi，需先安装 `mi` CLI）；或选 `custom` 并在 `acpCommand` 填写自定义命令行（如 `my-agent --acp`）。若 `PATH` 中已安装对应 CLI 会优先直接启动（如 `opencode acp`、`kimi acp`、`agy acp --process-per-session`），npm 分发的预设回退到 `npx -y …`（`opencode-ai`、`pi-acp`、`@github/copilot`、`@moonshot-ai/kimi-code`、`@augmentcode/auggie`、`@kilocode/cli`）。当 `PATH` 中没有 `npx` 时，插件会自动查找通过 `fnm`（default 别名）安装的 Node，直接运行 npm 的 `npx-cli.js` 并把 Node 目录前置到子进程 `PATH`；`pi` 预设还会把已安装的 `pi` 路径通过 `PI_ACP_PI_COMMAND` 传入。`cursor` 使用 `cursor-agent acp`，`goose` 使用 `goose acp`，`amp` 使用 `amp-acp`。Agent 自行完成模型登录，不使用插件密钥。
- Agent 进程在首次 Agent 提问时启动，同一会话跨轮复用；在新建/清空、切换对话或模式、设置变更、工作区切换、Agent 退出或点击停止（发送 `session/cancel`）时重置。每个对话会在聊天历史中记录关联的 ACP 会话 ID（`acp_session_id`）；关闭标签或重启插件后重新打开已归档对话时，若 Agent 声明支持 `session/resume` 会尝试恢复该会话；否则若支持 `loadSession` 会通过 `session/load` 重新载入并回放该会话历史（本地消息会先备份，未收到回放时恢复；载入失败则回退新建 `session/new`）；两者都不支持时创建 `session/new`。清空对话、关闭/删除当前 ACP 会话或导入历史会清除记录的会话 ID。每个对话还会独立记录自己的 Agent 后端/预设（`agent_backend`、`acp_agent`）：从右上角 **＋** 菜单切换 ACP 预设或默认 Agent（rig-agent） 只作用于新建/当前标签页，不会重置或统一其他标签页的 ACP Agent 与运行中会话；新标签页继承当前对话的 Agent 选择，重新打开历史对话或重启插件后会按该对话保存的预设恢复并使用匹配的 Agent 续接会话。保存/恢复默认页面设置及 Winc 设置变更只把新的 Agent 默认值应用到当前对话，其他已打开对话保留各自选择；切换工作区仍会重置所有标签页。
- 右上角 **＋** 菜单可切换到默认 Agent（rig-agent），或通过 **选择 ACP Agent…**（Winc 选择器列出全部 ACP 预设，不再把全部预设铺在菜单里）切换 ACP 预设；并管理 ACP 会话：**新建 ACP 对话**、刷新 `session/list`（分页时提供 **加载更多 ACP 会话**）、加载/恢复已存会话、关闭/删除当前会话、在 Agent 声明实验性 `session/fork` 时派生当前会话，在 Agent 声明认证方式时登录，查看 **ACP 状态…**（`auth/status`）、**退出 ACP 登录**（`logout`）、配置/禁用 ACP Provider（`providers/list`/`providers/set`/`providers/disable`）、编辑 **ACP 会话选项…**（`session/options`）、切换 **显示/隐藏已归档 ACP 会话**（`session/list` 归档过滤，条目标记 `(archived)`）以及 **归档当前 ACP 会话**（`session/archive`，支持 `session/unarchive`）。Agent 声明配额时显示 `quota/status`，并随 `quota/status_update` 通知更新。加载会话列表后菜单还会显示 **搜索 ACP 会话…**，点击后在输入框上方打开可搜索会话面板（可按标题、会话 ID、cwd 或更新时间筛选，面板内提供刷新与加载更多，选择后加载/恢复对应会话）。`agent` 类型方式会调用 `authenticate`；`terminal` 类型方式（`type: "terminal"`、`args`、`env`）会通过 `winc/openTerminal` 在真正的 Winc 交互终端中重放配置的 Agent 启动命令（已声明 `auth.terminal` 客户端能力），追加该方式的参数并合并环境变量，并在提示中显示终端编号。终端以退出码 0 结束时，会自动重试此前因认证失败的消息（提示 `ACP 登录完成——正在重试上一条消息…`）；非 0 退出会提示失败。工作区 `.winc-complete/mcp.json`（回退 `.mcp.json`）配置的 MCP 服务器会作为 `mcpServers` 随 `session/new`/`session/load`/`session/resume` 转发，并按 Agent 的 `mcpCapabilities.http`/`sse` 过滤不支持的 HTTP/SSE 服务器（stdio 始终保留）。Winc 上报的附加工作区目录会在 Agent 声明 `sessionCapabilities.additionalDirectories` 时，作为 `additionalDirectories` 随 `session/new`/`session/load`/`session/resume`/`session/fork` 发送（远程目录会跳过，收到 `winc/foldersChanged` 时只更新附加目录、不会把主工作区根目录替换成第一个附加目录）。`usage_update` 在面板底部显示为 `ACP 用量：used / size Token（pct%）`（含可选费用）。
- 可设置 `acpInitCommand`（设置页 **ACP 启动前命令**）在每次启动任意 ACP 预设或自定义命令前执行 Shell 指令，例如 `fnm use 26`、`source ~/.nvm/nvm.sh && nvm use 22`、`set VAR=1` 或 `fnm exec --using=26 -- {command}`（`{command}` 表示 Agent 命令，省略时自动以 `&&` 追加到末尾；多行也会用 `&&` 连接）。单独写 `fnm use …` 时会自动先加载 `fnm` 环境（Windows 执行 `fnm env --shell cmd`，Unix 执行 `eval "$(fnm env --shell bash)"`）。配置了启动前命令后，npm 预设会保留裸 `npx -y …` 以便使用初始化 Shell 中选择的 Node/npx。配置文件键名同为 `acpInitCommand`。
- 流式更新会渲染到消息列表：`agent_message_chunk` / `agent_thought_chunk`、`session/load`/`resume` 回放的 `user_message_chunk` 用户消息、工具调用（`tool_call`、`tool_call_update`）、计划（`plan` 以及实验性的 `plan_update` items/markdown/file 与 `plan_removed`，按 plan id 记录并合并显示到待办卡片）、模式/配置选项（`session/set_mode`、`session/set_config_option`）、用量更新与可用命令。流式思考默认折叠为 **思考中…** 单行预览并提供 **展开/收起**（`acp_thought_toggle`）在固定高度滚动区内查看完整思考（上限 2000 字符，标题始终留在上方）；工具调用使用与默认 Agent 相同的分组操作摘要和折叠的 **详情** 结果。Agent 声明的斜杠命令通过输入 `/` 的斜杠补全面板（排在最前，可滚动显示全部匹配命令）与 `/help` 访问，不再常驻显示在输入框上方。命令的 `input.hint` 会显示为 `参数：<name>`；命名空间命令会折叠成可点击的下一级菜单（冒号分组如输入/选择 `/morph` 展开 `/morph:plan`、`/morph:work` 等；已有父命令的连字符分组如 `/goal` 展开主命令 `/goal` 及 `/goal-contract`、`/goal-status` 等），点击即可进入下一级。带可枚举 `input.hint` 的命令（如 `on|off|toggle`、`all | one-at-a-time`）会在斜杠面板或参数提示栏中显示可点击的下一级选项按钮，点击只插入完整 `/命令 参数 `，不会自动发送；无参数命令同样只插入 `/命令 `，由用户确认或补充后按 Enter/发送。面板出现可操作项时，输入框会声明按键（`up`、`down`、`tab`、`enter`、`escape`）：上下键循环移动高亮项，Tab/Enter 插入高亮命令/分组/选项（不自动发送），Escape 关闭面板直到草稿再次变化。命令说明与按钮 tooltip 会按 Winc 严格 `winc/update` 节点上限裁剪（tooltip 不超过 500 字符），避免 Agent 的长 skill 描述导致整个斜杠面板更新被 Winc 拒绝。发送这些命令时会原样把 `/command …` 文本发给 Agent（优先于同名的插件 `/compact`、`/export` 等，且不会自动附加文件上下文）。思考程度/模型/模式下拉会标注设置名称（`模型：`、`思考：`、`模式：`），并合并与配置项重复的会话模式（pi-acp 会同时以 modes 和 thought_level 暴露思考等级），在 `current_mode_update` / `config_option_update` 到来时保持同步。布尔配置项已完整支持：客户端声明 `session.configOptions.boolean`，发送 `session/set_config_option` 时对布尔项携带 `type: "boolean"` 与布尔值。计划更新也已支持：客户端声明 `plan`，按 plan id 跟踪 `plan_update`（items/markdown/file）与 `plan_removed`，并合并到待办卡片。会话提醒与上下文压缩也已支持：客户端声明 `session.notices` 与 `session.compaction`，在输入区提示中显示 `notice` 更新，并按 compaction id 在 `acp_compaction_card` 卡片中显示 `compaction_update` / `compaction_summary_chunk` 的状态、摘要与失败原因。附加的上下文会以 ACP 内嵌 `resource` 块发送（可解析为工作区文件时为带行范围片段的 `file://` URI，否则为 `winc-complete://context/...`），Agent 未声明 `embeddedContext` 时自动回退为文本块。认证相关错误会显示 `ACP agent 需要登录认证——请点击右上角 + → ACP 登录认证。`；登录成功后会保留原提示词并自动重试一次上一条因认证失败的消息（提示显示 `— 正在重试上一条消息…`）。`session_info_update` 通知会更新对应的会话列表项（`title`/`updatedAt`）以及当前对话/标签标题，加载/恢复/刷新会话后也会应用 `session/list` 返回的标题；手动重命名的对话会锁定标题（`title_locked`），不会被自动标题或 ACP 会话标题覆盖。进程退出类错误（`-32099`）会显示实际启动命令和完整的 stderr 尾部（最多 64 KiB），面板中的错误/提示会完整显示（多行日志使用等宽字体），不再截断。`initialize` / `session/new` / `session/resume` 超过 45 秒会以 `-32098` 超时并重置连接，不再一直显示 `正在连接 ACP agent…`（测试可用 `WINC_COMPLETE_ACP_TIMEOUT_MS` 调整）。预设启动会优先使用 `fnm` 默认 Node 而不是 `PATH` 中较旧的 `npx`，并把该 Node 目录前置到子进程 `PATH`（`pi` 预设优先使用该 Node 目录中的 `pi`）。
- 子代理子会话：按标签页跟踪 `subagent_update` 报告，并在消息区以 `acp_subagents_card` 卡片显示名称、状态、描述/错误、最新步骤、**查看/收起**日志（消息、思考、工具步骤、子代理回复）以及 Agent 允许取消时的**停止**按钮。子会话上的更新（`agent_message_chunk`、思考、工具、`session_message`/`session_message_chunk`）会路由到对应子代理，不混入主消息流；子代理发出的权限请求会被接受并标注子代理名称；停止只对子会话发送 `session/cancel`，不影响主会话与其他子代理。
- 富图片支持：当 Winc 协议 revision ≥37 时，消息中的图片以及 ACP Agent/工具返回的图片会以真实的 Winc `image`/`svg` 节点显示（先通过 `winc/putImage` 上传，不在页面引用后用 `data: null` 释放）。支持在输入框粘贴图片、把图片拖入聊天区/输入框、一次选择多张图片、在 Winc 文件/标签右键菜单选择 **将图片附加到 Winc Complete 对话**，或使用 `@image:路径`。粘贴和 Agent 图片会缓存到磁盘并跨重启保留；只发图片不带文字也可以发送。
- MCP 管理与内置 `winc` 服务器：ACP 会话会自动获得内置只读 `winc` MCP 服务器（`--mcp-workspace`，提供 `read_file`、`list_directory`、`search_files`、`list_workspace_folders`，受工作区边界与敏感文件规则限制）以及工作区 MCP 服务器。**设置 → Agent 与上下文 → MCP 服务器** 会列出所有服务器，提供启用开关、状态、工具/提示词数量、传输方式与端点、**刷新 MCP**、**编辑 mcp.json**（打开或创建 `.winc-complete/mcp.json`）；失败服务器会内联显示错误，开关以 `mcp_disabled` 持久化，同时作用于默认 Agent 工具与 ACP 转发。MCP 配置还会合并用户级 `winc-complete/mcp.json`（工作区同名项覆盖）、跳过 `disabled: true` 项，并展开 `${NAME}`、`${NAME:-fallback}` 和 `${file:路径}` 引用。
- ACP 配置项按 Agent 预设记忆：模型、思考档位、详细程度与 fast 模式会在新会话、重开（`session/load`、`session/resume`、`session/fork`）会话及首条消息发送前自动恢复；旧式会话模式只保留在当前对话。**简洁对话**（`set_concise_chat`）可在主消息流中隐藏思考、工具调用与工具结果，不影响审批卡片和子代理卡片。
- ACP 路由与委派任务：**设置 → Agent 与上下文** 可配置 `acp_routing`（模式 `manual`/`suggest`/`auto`、可选决策模型、以及 ACP Agent 列表：预设/标签/角色/可选命令/启动前命令/模型/模式/额外配置项/默认/启用）。路由项的命令覆盖对任意预设生效；模型/模式/额外配置项在发送提示词前应用到委派会话。配置路由后默认 Agent 获得 `delegate_to_acp` 工具：在独立 ACP 连接/会话中执行（支持 MCP 服务器与附加目录；Agent 声明 `mcpCapabilities.acp` 时内置 `winc` 服务器通过 ACP 通道提供；支持 `systemPrompt`），把思考、工具步骤、计划/通知/图片与最终文本流式写入可展开的 `delegation_card`（Prompt/Thought/Steps/Output + 图片预览），支持单任务取消、重试/续接（`deleg_retry:<id>`、使用已保存 ACP 会话 ID 的 `deleg_resume:<id>`）、**在标签页打开** 快照、按连接路由权限、暂存审阅与连接隔离终端，并把最终回复作为工具结果返回。委派卡片随对话持久化，切换标签/重启后恢复（过期运行中任务变为已取消但保留重试/续接）。同一模型批次中的多个 `delegate_to_acp` 调用可并行执行。`suggest` 显示建议卡片，`auto` 直接自动委派（配置决策模型时非阻塞评估后自动委派），`manual` 关闭路由。显式标签/会话 ACP 切换保持不变。
- ACP 健壮性：MCP 服务器 `env`/`headers` 使用 ACP 的 `[{name,value}]` 格式，Agent 拒绝 MCP 时自动改用空列表重试；fs/终端请求按 session 隔离（支持子代理 cwd）；权限请求去重/取消/清理与 Stop 按连接隔离；已执行过工具的轮次遇到认证错误不自动重放；并发 `session/request_permission` 按队列依次等待审批；Stop 带 4 秒 watchdog，排队消息的 **停止并发送** 走同一取消/watchdog 路径并保留消息；延迟 `session/load` 支持排队消息；会话选择器优先 `session/resume`；手动加载/恢复失败恢复消息、摘要、会话 ID 与全部子代理/待办/计划/压缩卡片；Fork 清理继承卡片；ACP 可执行文件缺失时立即清晰报错。新增协议能力：`mcpCapabilities.acp` 通过 `mcp/message` 提供内置 `winc` 工作区 MCP 服务器；`sessionCapabilities.systemPrompt` 发送 `acpSystemPrompt`/`acpSystemPromptMode`；`sessionCapabilities.status` 在 resume/load 前预检已存会话；`sessionCapabilities.title` 把手动重命名同步为 `session/set_title`；`sessionCapabilities.options`/`archive` 提供 `session/options` 与 `session/archive`/`unarchive`（归档会话需切换后才显示）；`agentCapabilities.providers` 提供 `providers/list`/`set`/`disable`；`agentCapabilities.auth.status`/`logout` 提供认证状态与退出登录；`agentCapabilities.quota` 提供 `quota/status` 与 `quota/status_update` 显示。
- 范围说明：ACP 注册表/安装管理与自定义 Agent CRUD 界面因投入产出比低已移除；全部内置 ACP 预设保留，自定义 ACP 通过 `custom` 预设配合 `acpCommand` 使用，旧的已保存 `custom:<后缀>` 值会回退到 `custom` + `acpCommand`。
- ACP 会话会预热：通过 `+` 菜单选择 ACP Agent、进入 Agent 模式、新建/清空对话或保存设置时会先在后台连接并创建会话。底部输入框工具栏会立即显示该 Agent 的 `configOptions`（模型、思考强度、模式等下拉与布尔项）以及会话模式，切换时发送 `session/set_config_option` / `session/set_mode`（失败时保留旧值并显示错误）；ACP Agent 模式下隐藏内置提供方的模型快速切换与推理等级下拉。预热期间发送消息会等待会话就绪后再发送，不会重复创建会话。选项超过 12 个的 ACP 选择类配置项会以紧凑的当前值按钮展示（而不是很长的原生长下拉框）；点击后在输入框上方弹出可搜索选择面板（可按显示名称、原始值或描述筛选，当前值高亮），选择后发送 `session/set_config_option`。
- `session/request_permission` 会显示为同一套审批卡片；**允许一次** / **总是允许** / **拒绝** 分别选择对应的 `allow_once` / `allow_always` / `reject_*` 选项（无匹配选项时回 `cancelled`）。
- `fs/read_text_file` 优先读取编辑器未保存内容并遵守隐私规则；`fs/write_text_file` 限制在工作区内，敏感/忽略文件会被拦截，并通过 Winc `winc/writeFile` 暂存，在待确认卡片里提供差异 / 保留修改 / 撤销修改。客户端终端能力已支持（`terminal/create`、`terminal/output`、`terminal/wait_for_exit`、`terminal/kill`、`terminal/release`，通过 `terminal: true` 声明），cwd 限制在工作区内、带输出字节上限并在重置/停止时清理；每个终端都标记所属 ACP 连接，因此一个标签页的重置/断线不会访问或终止其他标签页的终端。`winc/terminalExited` 会路由到拥有该终端的标签页（后台命令、`@terminal` 上下文或 ACP 登录终端）；其他客户端方法返回 `method not found`。ACP 流式回复期间输入框保持可用：发送的消息会进入当前标签页的排队列表（`acp_queue_card`，显示“排队中”/“未发送”），可点击 **停止并发送**（取消当前回复并在结束后发送该条）、**立即发送**（停止后恢复队列并发送）或 **移除**；正常结束时按顺序自动发送排队消息，点击停止、出错或断线会把剩余排队消息标记为“未发送”并暂停，需点击“立即发送”。排队消息保留发送时附带的上下文与图片，也支持只发图片或只发上下文（不输入文字）排队，切换标签页互不影响；清空对话、切换模式/重置设置/切换工作区会清空队列。`$/cancel_request` 会关闭待处理权限卡片并回复 `cancelled`。

## Winc 编辑器集成

- **可点击路径**：工具结果中的 `path:line[:column]` 会生成 **Open** 按钮，经 `winc/openFile` 跳转到对应文件与位置。
- **页面定位与选择器**：`winc/reveal` 将对话页滚动到审批卡片与 `/help` 面板；设置页 **选择** 按钮经 `winc/showPick` 选择对话模型；`winc/chooseFile` 用于附加图片与导入历史。
- **诊断 / 装饰 / 行标记**：为 FIM 上下文抓取的 LSP 诊断同时通过 `winc/setDiagnostics` 发布；幽灵建议激活时用 `winc/setDecorations` 在当前行显示 `AI` 装饰；Agent 暂存修改通过 `winc/setLineMarks` 发送新增/修改/删除行标记（保留/撤销/拒绝时清除）。
- **终端集成**：输入框终端按钮经 `winc/openTerminal` 打开 Winc 终端；用 `winc/listTerminals` + `winc/terminalOutput` 轮询输出到 `@terminal` 上下文，`winc/terminalExited` 停止轮询。
- **编辑器命令与格式化**：Agent 工具 `run_editor_command` 与 `send_editor_keys` 调用 `winc/runCommand` / `winc/sendKeys`；`main.formatting` 将插件注册为全语言格式化提供者并处理 `winc/format`（rustfmt、ruff/black、prettier、gofmt、clang-format 或 `WINC_COMPLETE_FORMATTER` 覆盖），返回整文档 `edits`。
- ACP 模式下插件自己的聊天历史仅用于展示（会话上下文由 Agent 维护），切换对话会重置 ACP 会话。

## 快捷键与状态栏

| 操作 | 快捷键 | 说明 |
| --- | --- | --- |
| 接受建议 | `Tab` | Winc 原生 ghost text 接受 |
| 取消建议 | `Esc` | 同时取消在途请求 |
| 立即触发补全 | `Alt+\` | 跳过禁用语言与错误冷却 |
| 暂停 / 恢复自动补全 | `Alt+Shift+I` | 或点击状态栏 |
| 打开对话面板 | `Ctrl+Alt+C` | 侧面板对话 |

状态栏显示模型短名，或 `No Key` / `No URL` / `No Model` / `Paused` 及错误标签（`Auth Error`、`Rate Limit`、`No Balance`、`API Error`、`Network Error`）。悬停显示提供方/模型、请求数、token 与缓存命中率；出错时点击清除冷却，否则切换暂停。

## 设置

以下所有非密钥设置都在对话面板 **齿轮** 设置页中编辑，并保存到 `%APPDATA%\winc-complete\panel-settings.json`；Winc 插件设置页只保留 API Key 字段（`deepseekApiKey`、`codestralApiKey`、`customApiKey`、`anthropicApiKey`）。

| 设置 | 默认 | 说明 |
| --- | --- | --- |
| `provider` | `deepseek` | `deepseek`、`codestral`、`ollama`、`custom`、`anthropic` |
| `deepseekApiKey` / `codestralApiKey` / `customApiKey` / `anthropicApiKey` | *(凭据库)* | 存入系统凭据库；在 Winc → 设置 → 插件 → Winc Complete 中填写 |
| `baseUrl` | `""` | 自定义端点地址（如 `https://host/v1`）或非默认 Ollama 地址 |
| `model` | `""` | 覆盖默认模型（`custom` 必填） |
| `template` | `auto` | 自定义端点使用的 FIM 模板 |
| `contextSize` | `balanced` | `compact` / `balanced` / `large` 上下文与 token 预算 |
| `multiline` | `auto` | `auto` / `always` / `never` |
| `debounceMs` | `250` | 停止输入多久后请求补全（50–3000 毫秒） |
| `disabledLanguages` | `markdown,plaintext` | 不自动触发补全的语言 id（逗号分隔） |
| `configFile` | `""` | 可选的 Continue 风格 JSON 配置（`models` + `roles`）；`autocomplete` 角色覆盖提供方/模型/Base URL/模板 |
| `chatModel` | `""` | 对话面板使用的模型（覆盖默认模型；`configFile` 中 `chat` 角色优先级更高） |
| `rulesFile` | `""` | 可选的 Markdown 规则文件，注入 Chat / Agent 系统提示词；留空自动读取 `AGENTS.md`、`.winc-complete/rules.md` 与 `.winc-complete/rules/*.md`。frontmatter `globs` 可按当前文件限定作用域（`always: true` 忽略 glob） |
| `autoContext` | `true` | 发送消息且未手动附加上下文时，自动附带当前编辑器选区（或当前文件） |
| `autoTitle` | `true` | 首条助手回复后用对话模型自动生成简短会话标题（一次很小的额外请求；保留手动重命名；ACP 对话保持原行为） |
| `approvalPolicy` | `ask` | Agent 审批策略：`ask` 每次询问、`edits` 自动允许文件编辑、`auto` 自动允许全部（含运行命令） |
| `promptCaching` | `false` | 使用 Anthropic Claude 时添加显式 `cache_control: ephemeral` 缓存断点（系统提示词 + 最后一条消息）；其他提供方自动管理缓存。Anthropic 缓存读取/写入 token 会计入命中/未命中/写入用量，并按 `cache_read_per_million` / `cache_write_per_million` 计费（内置模型缓存写入按 1.25× 输入价计费；自定义覆盖未配置 `cache_write_per_million` 时默认同样按 1.25× 输入价计费） |
| `agentBackend` | `rig` | Agent 后端：`rig`（默认 rig-agent 循环；兼容旧值 `builtin`）、`acp` 外部 ACP Agent |
| `acpAgent` | `claude` | `agentBackend=acp` 时的 ACP 预设：`claude`、`codex`、`gemini`、`copilot`、`cursor`、`opencode`、`pi`、`cline`、`qwen`、`kimi`、`goose`、`amp`、`auggie`、`kilo`、`antigravity`、`mi`、`custom`（兼容别名；`custom` 使用 `acpCommand`） |
| `acpCommand` | `""` | `acpAgent=custom` 时使用的自定义 ACP 命令行（会覆盖预设） |
| `acpInitCommand` | `""` | 启动任意 ACP Agent 前执行的 Shell 指令（如 `fnm use 26`、`source ~/.nvm/nvm.sh && nvm use 22`）；支持 `{command}` 占位，`fnm use …` 会自动加载 fnm 环境 |
| `acpSystemPrompt` | `""` | 可选的 ACP 客户端系统提示词，仅在 Agent 声明 `sessionCapabilities.systemPrompt` 时随会话生命周期请求发送（委派会话同样生效） |
| `acpSystemPromptMode` | `append` | `append`（默认）或 `override`（仅当 Agent 声明支持覆盖模式，否则回退为 append） |
| `promptCacheKey` | `""` | 可选的 OpenAI 兼容 `prompt_cache_key`，非空时转发给 Custom/DeepSeek 对话请求 |
| `promptCacheRetention` | `""` | 可选提示词缓存保留策略（`in_memory` 或 `24h`），未配置时不发送 |

### 多会话标签页

聊天页顶部显示会话标签栏（`session_tabs`），每个打开的会话一个标签；运行中/预热中的标签显示 `●`，每个标签带关闭 `×`，末尾 `+` 可新建标签。每个标签独立保存对话消息、草稿/附件、ACP 进程与会话、模型/模式控件、待审批/权限请求、待办、已修改文件、后台终端和流式状态；切换标签不会停止 ACP 进程或重建会话。后台标签的流式输出、工具调用和标题生成会按标签路由回原标签。新建聊天（`new` / `session_tab_new` / `+` 菜单的新建聊天、新建 ACP 对话）即使当前标签为空也总会新建标签，空标签默认显示为 `New chat #1`、`New chat #2` 等以区分；从历史打开会话时会创建或复用标签，历史记录仍作为共享归档保留所有会话。关闭正在运行（流式输出、Agent 回合、ACP 排队/子代理/等待审批/预热中）的标签会先显示确认卡片，可保留或确认关闭；确认后关闭标签会停止该标签的 ACP 进程、流式任务、后台终端并清理挂起请求；关闭最后一个标签会新建空对话并保留当前的 Chat/Agent 模式。打开的标签页布局（顺序、当前活动标签、每个标签的 Chat/Agent 模式、非空输入草稿、附加的上下文项和图片）会持久化到 `<chat-history>.tabs.json`（可用 `WINC_COMPLETE_TABS_STATE` 覆盖路径），插件下次启动时自动恢复；已删除的对话或损坏/重复的状态会被安全跳过，恢复的 ACP 模式标签会预热并恢复已记录的 ACP 会话。对话历史以及每个对话的 ACP 会话 ID 仍会持久化。Next Edit 的预测结果会按发起标签路由；等待内置工具审批或 ACP 权限授权的标签会在标签栏显示 `! <标题>` 并在提示中说明等待审批，处理完成后恢复正常/运行标记。

### 日志与问题定位

插件的全部日志（含 DEBUG）都会带 UTC 时间戳追加写入 `%APPDATA%\winc-complete\logs\winc-complete.log`（可用 `WINC_COMPLETE_LOG_FILE` 覆盖；若重定向了面板设置路径，则写在同目录的 `logs/` 下；超过 4 MiB 轮转为 `.log.old`）。日志包含插件启动、关键 Winc 请求、ACP 启动命令/环境/pid、initialize 与会话创建、ACP Agent stderr、非 JSON stdout、超时与错误。打开 **设置 → 诊断**（`settings_tab:3`）可在面板内查看最新日志，并提供 **刷新日志** / **清空日志文件**。插件不会主动记录 API Key。
| `embeddingModel` | `""` | 可选的嵌入模型，用于 `@codebase` 语义检索与 FIM 语义上下文（留空关闭） |
| `embeddingBaseUrl` | `""` | 可选嵌入端点 Base URL 覆盖 |
| `terminalContext` | `true` | 把最近一次已批准终端输出加入 FIM 上下文 |
| `clipboardContext` | `false` | 把清理后的剪贴板文本（`// Clipboard:`，2000 字符）加入 FIM 上下文 |
| `candidates` | `1` | 请求的行内补全候选数（1–4），用 `Alt+]` / `Alt+[` 切换 |
| `contextWindow` | `0` | Chat 上下文窗口覆盖（Token，`0` 表示按模型名启发式）；同时用于发送前历史裁剪 |
| `alwaysAllowTools` | `""` | 以逗号分隔的 Agent 工具名，在所有对话中自动允许（点击「总是允许」也会更新） |

### 模型配置文件示例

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

`apiKey` 只能填插件声明的密钥设置名（`deepseekApiKey`、`codestralApiKey`、`customApiKey`），真正的值仍来自系统凭据库。

## 隐私与权限

- `file` — 读取当前文档与工作区文件作为上下文。
- `edit` — Winc 显示行内幽灵文本（`winc/setGhostText`）所需；插件不会写文件。
- `process` — 通过 stdio JSON-RPC 运行本地 `.winc-bin/winc-complete` 引擎，并在 Agent 模式下经 Winc `winc/run` 执行已批准的 `run_command` 命令。
- 敏感文件（`.env*`、密钥/证书、`id_rsa*`、`secret*`/`credential*`/`password*` 等配置或脚本，以及 `.git/`、`node_modules/`、`target/`、`.venv/`、`venv/`）不会触发补全，内容不会发往模型服务。
- 可在工作区根目录放置 `.winc-completeignore`（gitignore 语法），让额外路径不参与补全与跨文件上下文；保存后自动重载。
- 使用远程提供方时，光标前后的代码前缀/后缀、跨文件片段以及 LSP 解析出的定义会发送至对应 API；Ollama 完全在本机运行。
- `agentBackend=acp` 时，外部 Agent 是独立的本机进程，会收到您的提问、附加上下文及其请求的工作区文件内容；它的模型登录与网络请求不受插件控制。插件侧的读写仍遵守工作区边界、敏感文件规则与 `.winc-completeignore`。
- 默认 Agent（rig-agent）的 `fetch_url` 会在您批准后从本机向模型给出的 URL 发起 HTTP(S) GET 请求，并把响应文本发回模型服务；审批卡片会显示完整 URL。

## 调试

启动 Winc 前设置 `WINC_COMPLETE_LOG=debug`，诊断日志会输出到 stderr。

## 许可证

[MIT](./LICENSE)
