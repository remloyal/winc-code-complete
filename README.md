# Winc Complete

面向 [Winc](https://github.com/DEEIX-AI/Winc)（`>= 0.4.0`）的 Rust 代码插件（id：`remloyal.winc-complete`，当前预览版本 `0.0.20`，MIT）。

插件以 JSON-RPC 2.0（stdio，`Content-Length` 帧）与 Winc 通信，提供一个 Winc 内的轻量 AI 工作台：

- **FIM 行内补全**：DeepSeek / Codestral / Ollama / 自定义 OpenAI 兼容端点，Continue 风格模板、跨文件上下文、LSP 定义/hover/诊断、语义检索、补全缓存、多候选与 Next Edit。
- **对话面板**：多标签会话、历史/搜索/置顶/分支/导入导出、规则文件、`@` 上下文与图片多模态、斜杠命令面板、上下文压缩；模式菜单选择 Chat / Agent / Plan / Goal（Plan 只读探索 + `exit_plan_mode` 计划审阅并跨重启恢复，Goal 持久化目标 + `update_goal` + 自动续跑（默认不限轮次，`/goal max <N>` 可选上限）+ `/goal` 命令与流式期间可用的安全控制命令，模式按标签页持久化）。
- **默认 Agent（rig-agent）**：`rig-agent` `AgentRun` 编排模型回合，插件引擎负责 HTTP/流式传输、工具执行、审批、MCP、暂存写入、上下文与历史；Agent 回合无固定步数上限。工具包括读写/搜索/glob、`edit_file`/`create_file`、`run_command`/后台终端、`apply_patch`、`delete_file`/`move_file`（回收站 + 审阅卡片）、LSP、`fetch_url`、`search_codebase`、`update_todo`、`spawn_subagent`、`delegate_to_acp` 等。
- **外部 ACP Agent**：支持显式会话后端或由默认 Agent 工具委派/路由到 ACP v1 Agent；会话生命周期（new/load/resume/fork/close/delete）、权限队列、终端、MCP 转发、队列发送、会话搜索、标题同步、providers/auth status/logout/quota/session options/archive 等扩展能力。
- **默认 Agent 子代理**：同批并行执行、命名持久会话、角色提示词与模型覆盖；`mode:"workspace"` 可编辑/删除/移动工作区文件并调用已启用 MCP 工具，由父级审批后经插件引擎进入审阅状态。
- **MCP**：stdio / Streamable HTTP / 旧版 SSE；OAuth 2.1 发现与 PKCE、重新授权与清除认证；resources/templates/prompts 浏览与订阅刷新；逐工具禁用开关（默认 Agent、ACP 转发与内置 `winc` 服务器统一生效，转发时使用 `--mcp-proxy` 过滤）。
- **审阅与安全**：staged write + diff/keep/reject、逐文件/逐块撤销、敏感文件与 `.winc-completeignore`、工作区边界、编辑器未保存内容保护、删除进回收站；API Key 只存 Windows 凭据管理器并经 `winc/getSecret` 读取。
- **界面折叠与思考记录**：工具批次按操作摘要分组折叠（`已查阅 N 项 · 已执行 N 条命令 · 已修改 N 个文件`），展开后工具详情包含参数与结果；长展开内容放在 `maxHeight` 固定高度滚动区中，展开时通过 `winc/reveal` 把标题/收起定位回视口。模型推理/思考（OpenAI `reasoning_content`/`reasoning`、Ollama `thinking`、Anthropic thinking 块）实时折叠显示并随消息完整持久化（对齐 DSH/ZCode，不设字符/字节固定上限，靠模型输出上限与历史裁剪/上下文压缩清理旧消息），可展开查看，不回传给模型；工具批次与整轮耗时显示在工作摘要和回复标题中；ACP 流式思考同样折叠为单行预览。

## 架构

```
src/
├── main.rs           插件入口（JSON-RPC 分发、日志、MCP 代理/内置工作区服务）
├── rpc.rs            Content-Length stdio JSON-RPC 传输
├── config/           设置类型、provider 配置、Continue 风格 roles
├── autocomplete/     FIM 生成、模板、上下文（crossfile/LSP/embeddings）、缓存与后处理
├── chat/             核心会话模型与纯逻辑
│   ├── session/      消息/对话/历史/裁剪/上下文
│   ├── llm/          多 provider 传输、模型目录、计价、Anthropic 客户端封装
│   ├── tools/        工具定义、参数摘要、审批策略、回收站、路径与输出限制
│   ├── commands/     本地斜杠命令解析
│   ├── page/         Winc 页面渲染（chat/settings/ACP/委派/子代理/图片/命令补全）
│   ├── panel_settings/ 页面设置草稿与持久化
│   ├── subagent.rs / routing.rs / cost.rs / image.rs / ...
├── acp/              ACP v1 客户端、协议类型/参数/解析与 mock（测试）
├── host/             Winc 宿主侧引擎（Engine）
│   ├── engine/       RPC 事件循环、标签页（TabState）与跨模块调度
│   ├── chat_panel/   对话/Agent 回合、工具执行、审批、MCP、审阅、子代理
│   ├── acp_panel/    ACP 会话连接、事件、控制与权限
│   ├── agent_backend/ 默认 rig 后端、ACP 委派与路由
│   ├── editor.rs / documents.rs / ghost.rs / format.rs / path_links.rs ...
├── mcp/              MCP 客户端（stdio/HTTP/SSE）、配置、resources、代理
├── mcp_oauth/        OAuth 2.1 发现、动态注册、PKCE、回调与 token 存储
└── workspace_mcp.rs  内置只读工作区 MCP 服务器（含禁用工具过滤）
```

依赖关系以 `host::Engine` 为宿主引擎、`chat` 为状态与渲染逻辑、`acp`/`mcp`/`mcp_oauth` 为协议层；页面通过 `winc/render` / `winc/update` 渲染，交互经 `winc/activate` / `winc/submit` / `winc/input` 回到引擎。

## 开发与验证

要求 Rust 工具链 `1.97.1`（见 `Cargo.toml`）。

```bash
# 单元测试 + e2e（当前 335 单测 + 143 e2e = 478）
cargo test --quiet

# 静态检查
cargo clippy --all-targets -- -D warnings

# 插件清单与资源检查（Windows）
"C:\Users\rain\AppData\Local\Programs\winc\winc.exe" plugin check plugins/winc-complete

# release 构建
cargo build --release
```

发布二进制位于 `target/release/winc-complete(.exe)`。本机调试/热更新：

1. 结束旧的 `winc-complete` 进程；
2. 将 release 二进制复制到 `plugins/winc-complete/.winc-bin/winc-complete.exe` 与已安装插件目录 `%APPDATA%\winc\plugins\remloyal.winc-complete\.winc-bin\winc-complete.exe`；
3. 在 Winc 插件意外停止面板点击「重新启动」，并在日志确认 `initialized: protocol_rev=...`。

### 测试环境变量

e2e 测试通过环境变量隔离真实用户数据，避免读写本机配置/历史：

- `WINC_COMPLETE_CHAT_HISTORY`、`WINC_COMPLETE_PANEL_SETTINGS`、`WINC_COMPLETE_TABS_STATE`、`WINC_COMPLETE_LOG_FILE`、`WINC_COMPLETE_EMBEDDINGS_CACHE`、`WINC_COMPLETE_AGENT_DATA`、`WINC_COMPLETE_IMAGE_CACHE`
- `WINC_COMPLETE_MCP_TOKENS`（覆盖 OAuth token 缓存路径）、`WINC_COMPLETE_MCP_USER_CONFIG`
- ACP mock：`--acp-mock` 与 `WINC_ACP_MOCK_*` 环境变量（如 `WINC_ACP_MOCK_MCP_ACP`、`WINC_ACP_MOCK_SESSION_STATUS`、`WINC_ACP_MOCK_TITLE`、`WINC_ACP_MOCK_SYSTEM_PROMPT`）

测试不写入真实密钥。开发脚本如在 Windows 下运行，中文 PowerShell 脚本需使用 UTF-8 BOM。

## 本机数据位置

| 内容 | 位置（可用环境变量覆盖） |
| --- | --- |
| 页面非密钥设置 | `%APPDATA%\winc-complete\panel-settings.json` |
| 聊天历史 | `%APPDATA%\winc-complete\`（`WINC_COMPLETE_CHAT_HISTORY`） |
| 标签页状态 | `<chat-history>.tabs.json`（`WINC_COMPLETE_TABS_STATE`） |
| 插件日志 | `%APPDATA%\winc-complete\logs\winc-complete.log`（`WINC_COMPLETE_LOG_FILE`） |
| MCP 用户配置 | `%APPDATA%\winc-complete\mcp.json`（`WINC_COMPLETE_MCP_USER_CONFIG`） |
| MCP OAuth token | `%APPDATA%\winc-complete\mcp-tokens.json`（`WINC_COMPLETE_MCP_TOKENS`） |
| 图片缓存 | `%APPDATA%\winc-complete\images`（`WINC_COMPLETE_IMAGE_CACHE`） |

API Key 存入系统凭据管理器（Winc `secret` 设置，运行时经 `winc/getSecret` 读取），不写入仓库、面板设置或日志。MCP token/OAuth 账号信息同样不记录日志。

## 路线与约束

- 插件会话作为主控：Winc 内是 **FIM + 默认轻量 rig-agent + 调度外部 ACP Agent**，不另做独立 ADE；Next Edit、历史增强、ACP 私有子代理视图、图片缓存策略等边缘功能保持兼容、不再扩展。
- 不保留旧实现/多余抽象层（旧 builtin 循环、`agentEngine`、`BackendDriver` 等已删除）；Rust 单文件按职责拆分，保持模块化。
- 版本号只在真正发版时递增；日常提交保持当前版本 `0.0.20`。
- 代码与文档不添加改编归属声明。

## 文档

- 插件使用说明（英文）：[plugins/winc-complete/README.md](plugins/winc-complete/README.md)
- 插件使用说明（中文）：[plugins/winc-complete/README.zh-CN.md](plugins/winc-complete/README.zh-CN.md)
- 变更记录：[plugins/winc-complete/CHANGELOG.md](plugins/winc-complete/CHANGELOG.md)
- 插件清单：[plugins/winc-complete/plugin.json](plugins/winc-complete/plugin.json)

## 许可

MIT（见 [plugins/winc-complete/LICENSE](plugins/winc-complete/LICENSE)）。
