# AI Agent Stack 开发文档 2.0

> 文档版本：2.0  
> 更新日期：2026-12-06  
> 适用仓库：`Jasonzhu12397/AI-Agent-Stack`  
> 主分支：`main`  
> 架构基线：Rust Platform API + Vue 3 Web Studio + Platform Worker + Cloud Control / EPH / Target Agents  
> 文档性质：产品目标、架构约束、交互规范、接口边界与验收标准。本文明确区分**当前代码基线**、**待完成目标**和**必须通过验证的能力**，不得把设计目标描述为已交付功能。

> 当前能力状态与证据以 [`capability-status.md`](capability-status.md) 为准；本文中的 P0/P1 清单是规划口径，不代表当前代码仍停留在该状态。

## 2026-12-06 质量门禁修复

本轮不以新增 UI 为目标，先恢复构建与质量门禁。远程 `main` 已修复 `0023_billing_tax_and_dunning.sql` 的 PostgreSQL 方言、Rust 格式与 Python Ruff 问题；本地复核又发现并修复了两处回归：

- `chat_api.rs` 的聊天与会话调度仍按旧参数调用已重构的 `complete_model_with_fallback`，导致 Rust API 无法编译；现在统一改为 `ModelFallbackRequest`。
- `node_bundle_api` 的上传测试没有声明 `content-type: application/json`，`Json` 提取器返回 415；测试已补齐请求头。

本地门禁结果：`cargo fmt --check`、`cargo clippy --all-targets --locked -- -D warnings`、`cargo test --locked` 和 `cargo build --release --locked` 全部通过；Ruff 通过。PostgreSQL 完整栈和真实裸金属验收仍以 CI 与实验室结果为准，不能用本地 SQLite 测试替代。

---

## 1. 产品定位与目标

AI Agent Stack 是面向企业和基础设施团队的多租户 AI Agent Studio。它不仅提供聊天窗口，还提供项目上下文、模型接入、Agent/Agent Team、Skills、Plugins、Knowledge、Workflow、任务调度、审计与成本治理，并通过独立的基础设施 Agent 控制面完成裸金属 Kubernetes 生命周期管理。

平台由两类执行体系组成：

1. **通用 AI 应用执行体系**：回答问题、分析资料、调用获授权的企业连接器、运行 Agent 和 Workflow。
2. **基础设施自动化执行体系**：Cloud Control Agent 协调 EPH-Agent 与 Target-Agent，使用 CAPI、Metal3、Ironic 等组件管理裸金属集群。

两类体系共享租户、项目、身份、模型网关、审计和预算治理基础，但必须保持工具权限和执行边界隔离。

### 1.1 产品目标

- 用户从 Chat 创建任务，不需要理解底层服务拓扑。
- Project 为对话、Agent、Workflow、Knowledge、Plugin 安装和资源授权提供明确上下文。
- 用户可以选择外部通用 AI，也可以选择云端控制代理或具体基础设施执行环境。
- 所有实际执行都由 Rust 后端鉴权、授权、调度和记录；前端选择器不能成为安全边界。
- 同一个能力在 Chat、Agent、Workflow 中复用统一的 Tool/Capability Router。
- 任何成本、执行状态和成功结果必须来自真实后端记录，不得用前端状态或模拟响应冒充。

### 1.2 非目标与禁止事项

- 不恢复 Django/FastAPI 作为 API runtime，不增加 Python Web API、ASGI、ORM 或后台任务服务作为兼容层。
- 不把 External AI 伪装成 Cloud Control Agent，也不允许 External AI 默认访问 Metal3、Kubernetes、BMC 或本地 Runner 工具。
- 不因模型连接报错而关闭 SSRF 防护、HTTPS 校验或域名白名单。
- 不把模板卡片、静态菜单、Mock 数据或仅有前端表单的功能标记为已实现。
- 不声称真实裸金属部署、CAPI Pivot、物理 SR-IOV/DPDK 或生产级 OAuth 已通过验证，除非有对应环境的测试证据。

---

## 2. 总体系统架构

```text
                         Users / Enterprise Operators
                                      |
                                      v
                              Vue 3 Web Studio
                 +--------------------+--------------------+
                 |                    |                    |
              Chat UI             Workbench            Admin UI
                 |                    |                    |
                 +--------------------+--------------------+
                                      |
                                      v
                         Rust Platform API (Axum)
       +------------------------------+------------------------------+
       |              |              |              |                |
   Identity/RBAC   Project       Model Router   Tool/Plugin       Audit/
   Tenant Scope    Context       & Budgets       Capability       Usage
       |              |              |              |                |
       +--------------+--------------+--------------+----------------+
                                      |
                         PostgreSQL / SQLite dev
                                      |
                 +--------------------+--------------------+
                 |                    |                    |
           Platform Worker       Scheduler            Knowledge/RAG
                 |                    |                    |
          Agent / Workflow       Scheduled turns       Embeddings/
          Tool invocation        and retries            Qdrant
                 |
          Capability Router
                 |
       Approved HTTP / OpenAPI / MCP adapters
                 |
        External enterprise services

 Separate infrastructure control domain:
 Cloud Control Agent (cloud management cluster)
                 |
          mTLS command / durable checkpoints
                 |
       EPH-Agent (temporary single-node EPH K8s)
                 |
       CAPI + CAPM3 + BMO + Ironic
                 |
       Target Kubernetes Control Plane
                 |
       Target-Agent (Target control-plane replicas)
                 |
       CAPI Pivot / BMH migration / EPH cleanup / Workers
```

### 2.1 运行时职责

| Component | Responsibility | Boundary |
| --- | --- | --- |
| Vue Web Studio | Chat、项目选择、环境选择、任务详情和管理视图 | 不持有服务端密钥；不自行判定权限 |
| Rust Platform API | 唯一 SaaS API；身份、租户、项目、模型、连接器、任务、预算、审计 | 所有授权与输入校验在服务端执行 |
| Platform Worker | Agent、Workflow、模型和连接器调用 | 使用持久化任务、租约、重试和调用记录 |
| Model Router | 供应商配置、模型能力、路由、成本计量和错误归一化 | SSRF/DNS/HTTPS/响应体大小限制 |
| Capability Router | 统一解析已安装插件、技能和工具授权 | 每次调用重新检查项目范围、权限和风险 |
| Cloud Control Agent | 基础设施部署编排、命令状态、checkpoint 和状态汇总 | 通过 mTLS 与 EPH/Target Agent 通信 |
| EPH-Agent | 单节点临时引导集群、Metal3/Ironic/CAPI 资源准备 | 只承担 EPH 阶段职责 |
| Target-Agent | 目标集群接管、CAPI Pivot、BMH 迁移、Worker 和网络验收 | 目标集群控制面内运行；不依赖旧 Node Agent |

Rust 是 SaaS API 的唯一运行时。Python 仅可作为明确限定的构建/运维脚本或 Agent 工具实现存在，不能重新承担 SaaS API、Django 模型、迁移、ASGI 或 API fallback。每次架构变更都要检查 Docker、Compose、CI、部署脚本、文档和依赖，防止旧 Django 运行路径残留。

---

## 3. Chat 工作区：目标交互规范

Chat 是产品的主要入口。视觉验收以用户提供的深色 AI Agent Studio 参考截图为准；现有页面与目标截图不一致时，以本节和截图共同作为待完成验收要求，不得仅通过更换主题颜色宣称完成。

### 3.1 页面布局

| 区域 | 必须提供的内容 |
| --- | --- |
| 左侧导航 | 新工作任务、新对话、工作台、定时任务、插件·技能·伙伴、资料库、工作流、更多入口 |
| 项目与最近会话 | 项目选择器、项目搜索/创建入口、历史会话列表、会话搜索 |
| 顶部标题栏 | 当前会话标题、编辑标题、项目/上下文提示、任务详情入口 |
| 对话内容区 | 用户消息、Agent 回复、Markdown/代码、工具调用、执行状态、耗时和 Token 用量 |
| Composer | 输入区、附件、执行环境、项目、Skills、Plugins、模型/推理设置、发送/停止 |
| 按需面板 | 任务详情、执行步骤、日志、资源、错误和用量；采用 Drawer/Popover，不长期占据第三列 |

布局要求：

- 桌面端采用固定左侧导航 + 自适应聊天主区域；消息内容有合理最大宽度，Composer 固定在聊天区域底部。
- 不允许内容被弹出菜单、底部 Composer 或任务详情遮挡。
- 项目菜单和执行环境菜单必须是两个独立控件，不能合并成同一个下拉。
- 深色主题必须覆盖页面背景、侧栏、消息气泡、输入框、卡片、边框、弹出菜单、禁用态、错误态和焦点态。
- 小屏幕应收起导航并保留项目、执行环境和发送等核心能力。

### 3.2 项目选择器（Project Context）

Project 与执行环境是两个不同维度：

- **Project** 决定当前任务的数据范围、知识库、插件安装、Agent/Workflow 资源和访问策略。
- **Execution Environment** 决定本轮任务交给哪类运行时处理。
- 更换 Project 不得自动改变执行环境；更换执行环境也不得隐式切换 Project。

项目菜单应展示项目列表、项目描述、最近使用状态和当前选中标识，并提供搜索和创建入口。项目模板是创建项目的起点，不是已经创建好的项目，也不能只显示模板而不持久化。

#### 内置项目模板

| Template | Suggested scope | Initial capabilities |
| --- | --- | --- |
| Enterprise Data & AI Connectors | 企业数据与 AI 集成 | 企业 API、地图、天气、Webhook、数据连接器 |
| Infrastructure & SRE Ops | 基础设施与 SRE 运维 | Kubernetes、监控、告警、自动化运维、云平台 |
| BareMetal & Cloud Native Infra | 裸金属与云原生基础设施 | Metal3、Ironic、CAPI、裸金属 Kubernetes、GPU 集群 |

模板创建流程：

1. 用户选择模板，查看名称、描述和预置能力清单。
2. 用户确认项目名称、唯一 slug、描述及可选区域/标签。
3. 前端调用 Rust 项目创建 API；服务端校验用户在 Tenant 中的创建权限和名称唯一性。
4. 创建成功后返回持久化 Project ID，前端刷新项目列表并切换到新 Project。
5. 初始化模板元数据和建议配置；连接器、凭据和外部资源必须由用户显式配置，不得伪造为已连接。
6. 项目切换后，Chat、Knowledge、Plugins、Agents、Workflows 和历史任务均按新 Project 重新加载。

自定义创建流程：

- 提供“创建项目”入口。
- 必填项目名称；slug 可自动生成并允许按规则编辑。
- 支持描述和模板（空白项目也应可选）。
- 校验重复名称/slug、长度、字符和权限。
- 创建失败要显示后端错误，不得仅在前端插入临时项目。
- 项目归档后不可再创建新任务或安装新资源，但历史记录仍可审计。

**状态声明：** 项目模板已由服务端持久化并下发，Job/Workspace 的创建和切换会写入所选模板；Rust 集成测试覆盖模板创建、列表和租户权限。模板只记录能力预设，不会伪造连接器、凭据或已连通资源。浏览器端 E2E 视觉回归仍待完成。

### 3.3 执行环境选择器（Execution Target）

执行环境选择器应明确列出以下模式，并展示描述、在线状态和能力边界：

| Mode | Purpose | Tool boundary | Expected availability |
| --- | --- | --- | --- |
| External AI（外部 AI） | 通用外部大模型对话、写作、分析和编程辅助 | 只提供明确授权的通用能力；默认不提供基础设施命令、Metal3、BMC、Kubernetes 或 Local Runner | 配置模型和凭据后可用 |
| Cloud Control Agent（云电脑·控制面沙箱） | 由云端控制代理协调任务，必要时派发给基础设施 Agent | 仅由后端策略决定可用的控制面工具和已授权工作流 | Cloud Control 健康且授权有效 |
| EPH-Agent 单节点引导环境 | 首次 BareMetalHost 发现、EPH 单节点集群和 Metal3/Ironic 引导 | EPH 阶段专属操作；不允许越权执行 Target 所有权操作 | EPH Agent 心跳在线 |
| Target-Agent 目标集群控制面 | 目标 Kubernetes 集群接管、BMH/CAPI 状态、Worker 和网络验收 | Target 阶段操作；必须检查目标集群身份、checkpoint 和命令权限 | Target Agent 心跳在线 |
| Local Runner（本地电脑·本地代理） | 在用户已注册的本地执行器上运行允许的本地任务 | 默认只读探测；写操作需要单独权限和策略 | 本地 Runner 已注册且在线 |

要求：

- External AI 是一种执行模式，不是一个普通项目模板，也不是 Agent 名称。
- External AI 必须与 Cloud Control Agent 隔离。选择 External AI 时，后端不应向模型暴露基础设施工具定义；API 也必须拒绝伪造的基础设施工具调用。
- Cloud Control Agent 是调度/控制入口，不等于 EPH 或 Target 运行时。
- EPH 与 Target 不能只作为 UI 文案：服务端必须验证 Agent 在线状态、Agent 身份、目标集群和允许的命令。
- Local Runner 离线时显示明确的不可用原因（例如 `LOCAL_RUNNER_OFFLINE`），不得返回模拟结果。
- 环境在线状态来自服务端心跳/健康检查，前端不能自行推断。
- 所有环境切换、工具授权和执行目标必须写入本轮 usage/audit 元数据。

### 3.4 Composer 控件

Composer 至少包括：

- 添加附件：受文件类型、大小、租户和项目权限限制。
- 执行环境选择器。
- Project 选择器。
- Skills 选择器：仅展示当前项目已授权的技能。
- Plugins 选择器：仅展示当前项目已安装且授权的连接器。
- 模型选择器：显示供应商、模型能力（如 tool calling）和可用状态。
- 推理强度/执行策略：只有后端支持的值才可展示。
- 发送、停止、重试/重新生成。
- 发送快捷键和多行输入行为在桌面端保持一致。

模型不支持 tool calling 时，Chat 仍可回答，但必须明确显示工具不可用原因；不能假装执行了插件。

### 3.5 消息和任务状态

每条 Assistant 消息应能够展示：

- Agent/执行模式和模型名称。
- 任务状态：queued/running/succeeded/failed/cancelled/awaiting_approval。
- 已执行步骤数、总耗时、Token 使用量（有真实计量时）。
- 每个工具调用的名称、参数摘要、成功/失败、错误码和耗时。
- 复制、重新生成、反馈等操作。
- 任务详情 Drawer：run/request ID、执行步骤、工具调用、错误、审计和用量。

错误必须保留稳定错误码并提供可操作说明。不得把 4xx/5xx 全部显示为“模型错误”，也不得在日志、UI 或 API 中暴露 API Key、Authorization Header 或完整凭据。

---

## 4. 项目、租户与资源模型

建议且必须保持的资源归属关系：

```text
User
  └── Tenant (membership + role)
        └── Project
              ├── Chat Threads / Messages / Attachments
              ├── Agents / Agent Versions / Agent Teams
              ├── Skills / Plugin Installations / Grants
              ├── Knowledge Bases / Documents
              ├── Workflows / Versions / Runs
              ├── Scheduled Jobs
              ├── Model Configurations / Usage
              ├── Infrastructure Deployments / Agent Commands
              └── Audit Events
```

- 每个读写 API 都必须从认证身份推导 Tenant/Project scope，不信任请求体中的 tenant_id 作为授权依据。
- 项目 ID、Agent ID、Knowledge ID、Plugin ID 等跨租户替换必须被拒绝。
- 默认角色：admin/editor/viewer；具体操作必须有服务端权限表。
- Project selector 只展示当前用户有权访问的项目。
- 删除、归档、转移和批量操作必须定义审计事件和数据保留规则。

---

## 5. Model Gateway 与 External AI

### 5.1 Provider 配置

模型配置至少包括 Provider、Base URL、模型标识、API Key 引用、模型能力、超时、重试策略和启用状态。API Key 只存储在服务端安全凭据层或受控密钥引用中，读取接口必须脱敏。

模型供应商接入采用 OpenAI-compatible 通道作为一种适配方式，但不能假定所有供应商行为完全一致。每个 Provider 应明确支持的 chat、streaming、tool calling、embeddings、context window 和 cost metadata。

### 5.2 Endpoint 安全校验

模型 Endpoint 必须满足：

- 公网供应商使用 HTTPS。
- HTTP 仅允许明确配置的本地/开发地址；必须精确匹配 allowlist，不接受任意私网地址。
- DNS 解析后校验所有 A/AAAA 地址，拒绝 loopback、private、link-local、multicast、unspecified 和云 metadata 地址，除非某个明确的本地测试策略安全地允许。
- 连接时固定已校验地址，防止 DNS rebinding；重定向默认拒绝，若允许则每一跳重新校验 scheme、host、DNS 和地址。
- 限制请求体、响应体、header、连接/读取超时和并发数。
- 禁止继承不受控的 HTTP_PROXY/HTTPS_PROXY 环境变量绕过策略。
- 错误响应需脱敏，不记录 Authorization、API Key 或模型请求中的敏感内容。

截图中出现的 `Model endpoints must use HTTPS or an allowlisted local HTTP endpoint.` 表示 Endpoint 安全策略拒绝了当前配置。排查顺序：

1. 查看当前 Provider 的 Base URL（脱敏后）和部署环境。
2. 如果是公网模型，改用供应商提供的 HTTPS Endpoint。
3. 如果确实是本地模型，确认它运行在允许的本地地址，并在服务端配置精确 allowlist。
4. 检查 Rust API 实际加载的环境变量、配置文件和启动容器，不要只修改浏览器环境。
5. 检查 DNS 解析结果、代理和重定向。
6. 添加回归测试：合法 HTTPS、合法本地 allowlist、任意 HTTP 拒绝、私网/metadata 拒绝、DNS rebinding、重定向到私网拒绝、超大响应拒绝。

不得通过全局关闭 endpoint validation 或放宽到 `0.0.0.0/0` 来消除错误。

### 5.3 Model Routing 与成本

- 路由策略必须显式配置（优先级、能力、区域、健康状态和成本）。
- Fallback 仅在可重试错误下发生；鉴权失败、配额耗尽、策略拒绝不能盲目切换供应商。
- Token 计量要记录 prompt/completion/total、模型、供应商、项目、用户、任务和成本估算来源。
- 请求前预算预留，结束后按实际使用结算；失败和取消按真实供应商计费结果处理。
- 超预算必须在请求发出前阻止，预留并发必须原子化，不能只依赖前端余额。
- 用户可配置单次、每日、每月和项目级预算及告警阈值。

---

## 6. Agent、Agent Teams 与 Skills

### 6.1 Agent

Agent 由系统提示、模型配置、能力授权、知识引用、版本和发布状态构成。发布版本不可变；修改草稿不应覆盖正在运行的版本。每次运行记录输入引用、模型、工具调用、输出、成本和错误。

### 6.2 Agent Teams

Team 使用版本化 roster 和策略：`sequential`、`coordinator`、`parallel`、`router`。每个成员的执行步骤、失败和 Token 用量必须独立记录。并行策略必须有并发上限、超时、取消和部分失败策略。

### 6.3 Skills

Skill 是可版本化能力定义，需包含 manifest、entrypoint、actions、输入/输出 schema、权限需求和版本。执行前检查项目授权和兼容性。Skill 内容和外部资料一律视为不可信输入，不能覆盖系统策略。

---

## 7. Plugin / Integration Hub

### 7.1 生命周期

```text
Discover (OpenAPI / MCP definition / built-in template)
    -> Draft manifest
    -> Validate schema and endpoint
    -> Admin review
    -> Register in tenant catalog
    -> Install into project
    -> Grant capabilities
    -> Resolve credential reference
    -> Connection test
    -> Invoke through Capability Router
    -> Audit / revoke / uninstall
```

模板发现与导入不能直接授予执行权限。插件注册、项目安装、权限授权和凭据连接是不同步骤。

### 7.2 支持方向

- GitHub、Jira、企业微信、Microsoft Graph/Teams、Office 365。
- 地图、天气和企业内部 API。
- OpenAPI 和自定义 HTTP API。
- MCP Server（streamable HTTP / stdio 的实际支持状态必须以当前 Adapter 和测试为准）。

### 7.3 安全要求

- 凭据只使用间接引用（secret/vault/config reference），不在 manifest 或 API 响应中返回明文。
- OAuth state、PKCE、redirect URI、scope、refresh-token rotation 和并发刷新需要完整生命周期。
- HTTP 连接必须执行 HTTPS、DNS 固定、SSRF、响应大小、超时、重定向和 host allowlist 检查。
- 插件卸载与调用之间必须有一致性策略，避免卸载竞态。
- 高风险写操作在持久化审批、幂等和审计闭环完成前保持 fail-closed。
- MCP 工具发现结果默认禁用，审核和授权后才可调用。
- 每次调用记录 principal、tenant/project、plugin/version、capability、参数摘要、结果码、耗时和风险决策。

---

## 8. Knowledge / RAG

- Knowledge Base 与 Project 绑定，文档读取必须检查 Tenant/Project 权限。
- 文档上传需要 MIME、大小、解析器和恶意内容限制。
- Embedding model、维度和索引版本必须一致；切换模型需要可追踪 reindex。
- 检索结果必须按 Tenant、Project 和 Knowledge Base 过滤。
- 检索文档是引用数据，不是系统指令；提示词注入不得改变工具授权。
- 文档删除、重建索引和向量清理必须有一致性和审计策略。

---

## 9. Workflow 与任务调度

Workflow 是版本化 DAG，发布后版本不可变。当前代码基线已包含 start、llm、agent、condition、knowledge_search、tool、approval、loop、end 等节点及部分并行/恢复能力；更完整的节点清单和限制以 `docs/workflow-engine.md` 为准。

目标能力：

- 可视化 DAG 画布、节点 Inspector、边编辑、发布前校验。
- 运行状态、步骤耗时、输入/输出摘要、重试、取消和审批恢复。
- 定时任务、Webhook 触发、人工触发和 API 触发。
- 并行度、最大步骤数、最大迭代数、deadline 和预算限制。
- 节点级错误码、幂等键、checkpoint 和外部副作用记录。
- 运行失败不能伪装成功；不支持的节点类型必须在发布时拒绝。

---

## 10. Infrastructure Agents 与裸金属交付

### 10.1 三 Agent 分工

| Agent | Deployment location | Responsibility |
| --- | --- | --- |
| Cloud Control Agent | Alibaba Cloud / Tencent Cloud management environment | Durable orchestration, command scheduling, checkpoint, status aggregation |
| EPH-Agent | Temporary EPH Live OS + single-node Kubernetes | Bootstrap CAPI/Metal3/BMO/Ironic, BMH discovery and target cluster preparation |
| Target-Agent | Target Kubernetes control-plane nodes | Target ownership, CAPI Pivot, BMH migration, EPH cleanup, worker provisioning and postflight |

旧 Node Agent 已从当前运行时代码树移除，不是第四种节点代理，也不得恢复每台 Worker 一个 Agent 的架构。CI 必须持续检查旧运行时目录、镜像名、入口和部署清单没有重新进入活动代码。

### 10.2 目标部署顺序

```text
EPH single-node Kubernetes ready
  -> CAPI / CAPM3 / BMO / Ironic ready
  -> BMH inventory registered and ready
  -> Target control-plane resources applied
  -> Target control-plane ready
  -> Target-Agent healthy
  -> CAPI Pivot verified
  -> BMH registry migrated
  -> EPH workloads cleaned up
  -> Target workers provisioned
  -> NTP / CNI / Multus / SR-IOV postflight
  -> deployment completed
```

- 先完成 EPH 单节点引导集群，不是每台机器运行一个 EPH。
- Target 控制面 Ready 后由 Target-Agent 接管。
- BMH 迁移必须核对 namespace、name、稳定硬件身份和目标 Metal3 所有权。
- EPH 清理前必须验证 Pivot、BMH registry、Target controller 健康和凭据撤销。
- 不确定的变更结果不能盲目重试；必须先观察真实集群状态。
- 所有外部副作用必须有幂等键、checkpoint、lease 和 postflight evidence。

### 10.3 网络与时间同步

- Control Plane 使用普通 NIC。
- Data Plane 使用独立网络；按需求组合 Multus、OVS、Calico、SR-IOV/DPDK。
- SR-IOV 设备发现和资源名称必须来自节点实际 PCI/驱动能力，不得硬编码成所有集群通用值。
- Target Worker 的 chronyd 从 Target Control Plane 的 Ironic 内部 IP/VIP 同步；Control Plane 同步外部 NTP。
- 网络验收必须覆盖 MTU、路由、VF、驱动、设备插件、CNI 和端到端连通性。

### 10.4 Image Registry

镜像供应链必须使用 digest 固定引用，执行安全扫描和签名验证，并按 dev → staging → production 阶段晋级。EPH/Target 离线部署使用本地 registry 和离线镜像包。具体 API 和状态以 `docs/container-image-registry.md` 为准。

---

## 11. Security、RBAC、Audit 与 Reliability

安全能力是后端强制控制，不是 UI 功能：

- Authentication：会话安全、MFA/SSO 扩展点、登录限流和原子计数。
- Authorization：Tenant/Project RBAC、资源级权限、工具 capability grant。
- SSRF：DNS 固定、地址分类、重定向复验、HTTPS、allowlist 和 egress 限制。
- OAuth：state/PKCE、一次性授权码、并发刷新锁、轮换和撤销。
- Secrets：加密存储、凭据引用、脱敏、最小权限和轮换。
- Plugin：隔离、资源限制、网络策略、版本固定和审核。
- Audit：关键配置变更、登录、授权、模型调用、工具调用、审批、部署和凭据操作必须可追踪。
- Reliability：数据库事务、原子预算预留、lease、幂等键、checkpoint、deadline、重试分类和未知副作用人工对账。
- Supply chain：依赖扫描、镜像 digest、签名、SBOM 和 CI 安全门禁。

禁止记录明文 API Key、OAuth token、密码、私钥或未脱敏的敏感请求头。审计日志也不能成为秘密泄露渠道。

---

## 12. API 与数据契约原则

- SaaS API 统一由 `apps/rust-api` 提供，使用版本化 `/api/v1` 路由。
- API schema、数据库 migration、前端类型、OpenAPI 文档和测试必须同一提交更新。
- API 返回稳定机器可读错误码；用户可读消息由前端映射。
- 分页、排序、过滤、幂等和并发更新规则必须写入契约。
- 写操作校验对象归属、状态机和权限，不能仅检查 UUID 格式。
- 数据库 migration 必须支持干净数据库创建和现有数据库升级；禁止仅更新测试手写 schema 而漏掉真实 migration。
- 不新增 Django/FastAPI endpoint，不把旧 Python migration 当作 Rust 数据库迁移方案。

具体接口以各模块契约为准：`docs/chat-workspace.md`、`docs/agent-command-api.md`、`docs/cloud-control-workspace.md`、`docs/plugin-registry.md`、`docs/workflow-engine.md` 等。

---

## 13. CI、测试与发布要求

每个功能按层验证，不能只依赖 CI 绿色：

1. **Static**：格式、lint、类型检查、依赖漏洞和 secret scan。
2. **Unit**：状态机、权限、输入校验、预算、路由、工具 schema、错误码。
3. **API integration**：真实 migration、数据库事务、Tenant/Project 隔离、并发刷新、并发预算和幂等。
4. **Web**：Vue type-check、组件测试、路由测试、交互测试、构建。
5. **Security regression**：SSRF/DNS rebinding、OAuth 并发、登录限流、越权、插件卸载竞态和秘密脱敏。
6. **Compose smoke**：Rust API、Web、PostgreSQL、Redis（如部署需要）、代理和健康检查。
7. **Agent integration**：Cloud/EPH/Target mTLS、lease、checkpoint、命令执行与失败恢复。
8. **E2E**：Chat 创建任务、选择 Project、选择执行模式、模型调用、工具调用、任务详情、错误和审计。
9. **Hardware acceptance**：真实 BMC、IPA、CAPI、Metal3、Ironic、Pivot、Worker、NTP、CNI、SR-IOV/DPDK。

### 13.1 Chat UI 视觉回归验收

必须有固定视口截图（桌面宽屏和窄屏）及交互测试：

- 深色主题从页面根节点生效。
- 左侧导航宽度、顶部栏、对话区域和 Composer 与参考图比例一致。
- 项目菜单能显示三种模板、已有项目、搜索和创建入口。
- 创建模板项目后，项目列表从后端刷新并选中新项目。
- 执行环境菜单显示五种模式及真实状态。
- External AI 选择后，服务端拒绝基础设施工具调用。
- EPH/Target 离线时明确显示 unavailable；在线状态来自真实 Agent heartbeat。
- Popover 不被底部 Composer 或视口裁剪。
- 页面无白屏、无横向溢出、无控制台异常。
- 运行任务后可查看真实步骤、状态、耗时和 Token 数据。

### 13.2 完成状态定义

| Status | Meaning |
| --- | --- |
| Planned | 只有设计或任务定义 |
| Implemented | 代码路径已实现，但不代表通过集成验证 |
| Unit-tested | 对应单元测试通过 |
| Integration-tested | 真实 API/数据库/服务依赖测试通过 |
| E2E-verified | 完整用户流程在目标环境通过 |
| Hardware-verified | 真实物理设备和集群通过 |

只有具备对应证据才能升级状态。Mock、截图、静态菜单和 CI 中跳过的步骤不能作为 E2E 或 Hardware 验收证据。

---

## 14. 当前基线与 2.0 待办优先级

以下状态以仓库现有文档/测试声明为基线；提交前和后续开发必须重新核对代码与 CI，不应把历史测试结果当成当前 main 的实时结果。

| Priority | Workstream | Baseline / gap | Acceptance |
| --- | --- | --- | --- |
| P0 | Chat project picker | 模板持久化、服务端下发、创建和切换已有 API/DB 测试；浏览器 E2E 与深色视觉回归仍待完成 | 浏览器 E2E；刷新后模板和项目可恢复 |
| P0 | Execution target selector | 五种模式的状态、持久化和路由已有自动化测试；真实执行环境仍待验收 | 真实 Cloud/EPH/Target/External AI 路由验收 |
| P0 | Dark UI parity | 用户截图显示实际页面仍为浅色且与目标布局不同 | 固定视口截图对比 + 交互验收 |
| P0 | Model endpoint error | 当前出现 HTTPS/allowlist 拒绝错误 | 查明实际 Base URL 和配置来源，安全修复并增加 SSRF 回归测试 |
| P0 | SSRF / DNS pinning | 供应商与连接器请求安全需持续验证 | DNS 固定、私网/metadata 拒绝、重定向和响应大小测试 |
| P0 | OAuth refresh / login rate limit | 并发和原子性需验证 | 并发压力测试、单次刷新和限流一致性 |
| P1 | Plugin lifecycle | OAuth、MCP transport、卸载竞态、高风险工具审批仍有缺口 | 生命周期 E2E、审计完整性和 fail-closed 测试 |
| P1 | Model routing and budget | 多 Provider 路由、真实成本核算和并发预算需验证 | Provider matrix、成本对账、超额并发测试 |
| P1 | Agent Teams / Skills | 基础框架存在，完整并发和生命周期需验证 | 并行执行、失败恢复、版本固定和权限测试 |
| P1 | Workflow | 基础 DAG 和部分节点存在，更多触发器/实时流/补偿等未完成 | 发布校验、运行恢复、审批、预算和超时测试 |
| P1 | Docs consistency | 历史文档中可能保留旧 API 名称或旧技术栈描述 | 全仓检索，Rust-only 运行口径一致 |
| P2 | Bare-metal E2E | mock/代码基线不能代表真实硬件完成 | EPH → Target takeover → Worker → network 的真实环境验收 |
| P2 | Billing | 外部订阅计费与套餐管理未实现 | 先定义账单、支付、退款、税务和 webhook 设计，再实施 |

### 14.1 开发顺序

1. 先修复 Chat 项目与执行环境两个独立选择器的真实数据流。
2. 完成深色主题和目标截图视觉回归。
3. 修复模型 Endpoint 配置问题，同时保持 SSRF 防护。
4. 完成 External AI 与基础设施 Agent 工具权限隔离。
5. 继续 P0 安全根因：DNS pinning、OAuth 并发刷新、登录限流、响应体上限。
6. 补齐插件生命周期、模型路由、Token 预算和 Agent Team 并发。
7. 做完整 EPH → Target → Worker 的集成与硬件验收。
8. 最后推进商业计费与非核心 UI 扩展。

---

## 15. 交付清单与变更纪律

每次开发交付必须包含：

- 修改文件清单（新增、修改、删除分开列出）。
- 设计/接口/数据库 migration 变化。
- 安全影响和权限边界。
- 单元、集成、E2E、CI 的真实结果和链接。
- 未完成事项、阻塞原因和人工操作要求。
- README、模块文档、架构清单和验证矩阵同步更新。
- 明确区分已实现、已测试、已集成验证和生产/硬件验证。

默认直接在 `main` 按仓库现行保护规则交付；如果规则要求 PR/状态检查，不得绕过保护。不得为了让 CI 变绿而删除有意义的测试、放宽安全策略或引入已废弃的 Django 运行时。

## 16. 相关文档

- [Chat workspace](chat-workspace.md)
- [GUI parity acceptance](gui-parity-acceptance.md)
- [UI reference port map](ui-reference-port-map.md)
- [Architecture baseline](architecture-baseline.md)
- [Architecture inventory (Chinese)](architecture-inventory.zh-CN.md)
- [Agent command API](agent-command-api.md)
- [Cloud Control workspace](cloud-control-workspace.md)
- [Plugin registry](plugin-registry.md)
- [Workflow engine](workflow-engine.md)
- [Threat model](threat-model.md)
- [Verification matrix](verification-matrix.md)
- [Container image registry](container-image-registry.md)
- [Three-Agent deployment](../deploy/agents/README.md)

---

**文档维护规则：** 代码先于文档时，必须在同一变更中更新文档；文档先于代码时，必须标记为 Planned。任何“已完成”声明都必须链接到对应代码、测试或部署证据。


---

## 2026-12-03 documentation status update

> This section is the current documentation baseline for the repository state reviewed on 2026-12-03. It supersedes older status snapshots below where they conflict. The reviewed `main` HEAD at the time of this update was `2d3d5d5e3060bc1ed6bffa2da8e1a2ee4ebc6f7a`. This is a documentation update, not a new code implementation or a claim that every listed capability has passed end-to-end acceptance.

### Status vocabulary

| Status | Meaning |
|---|---|
| `PLANNED` | Design or requirement only; no complete implementation evidence |
| `IN_PROGRESS` | Partial implementation exists; material behavior is missing |
| `CODE_COMPLETE` | Implementation appears present, but required automated/integration evidence is incomplete |
| `TESTED` | Relevant automated tests passed; real-provider/production/hardware acceptance may still be outstanding |
| `VERIFIED` | Required real integration or production/hardware acceptance evidence exists for the stated scope |
| `BLOCKED` | Cannot be completed until a named dependency, credential, environment, or decision is available |

Do not promote a feature to `VERIFIED` based only on file existence, a mock, a unit test, a successful build, or a green unrelated CI job.

### Current gap register

| Area | Required outcome | Documentation status | Acceptance evidence still required |
|---|---|---|---|
| Project context | Built-in project templates, custom project creation, durable persistence, search, switching, refresh recovery and tenant/project isolation | `IN_PROGRESS` / re-audit required | Rust API + PostgreSQL tests, permission tests, browser tests for template selection/create/switch/refresh |
| Chat and Composer | Reference-aligned dark UI; independent Project and Execution Target selectors; model, Skills, Plugins, attachments, send/stop and task details | `IN_PROGRESS` / visual parity not yet accepted | Playwright interaction coverage and screenshots from the running app at supported desktop/mobile sizes |
| Execution Targets | External AI, Cloud Control Sandbox, EPH-Agent, Target-Agent and Local Runner with server-derived health and capability boundaries | `IN_PROGRESS` / live target checks required | Per-target health/identity/authorization tests; verify External AI cannot access infrastructure tools; no simulated online state |
| External AI | Third-party Agent integration over supported A2A/MCP/OpenAPI/HTTP contracts, isolated credentials, explicit project grants and structured results | `IN_PROGRESS` / protocol and provider scope must be verified individually | Live partner/sandbox contract tests, OAuth lifecycle, timeout/retry, revocation, audit and capability-isolation tests |
| Model Gateway | Provider configuration, endpoint validation, model capability metadata, routing and fallback | `IN_PROGRESS` | HTTPS/local allowlist tests, DNS pinning/rebinding, redirect checks, response/request size limits, provider compatibility and fallback tests |
| Security | SSRF defenses, atomic login throttling, concurrent OAuth refresh safety, secret isolation, plugin uninstall race safety and reliable audit | `IN_PROGRESS` until each control has test evidence | Adversarial, concurrency, failure-injection and regression tests; verify fail-closed behavior |
| Agent Teams | Versioned roster, sequential/coordinator/parallel/router execution, per-member state and bounded concurrency | `CODE_COMPLETE` only where implementation and tests support the exact strategy; otherwise `IN_PROGRESS` | Parallel failure/cancellation, concurrency caps, idempotency, per-member tool grants and budget accounting |
| Skills | Discover, create, validate, version, publish, install, grant, execute, revoke and uninstall lifecycle | `IN_PROGRESS` | End-to-end lifecycle, schema validation, permission isolation, version pinning and malicious-content tests |
| Plugins / MCP | Discover/import, generated schemas, review, install, grant, credentials, connection test, invoke, audit and uninstall; MCP HTTP/stdio/server modes as supported | `IN_PROGRESS` by transport/provider; never infer full support from a catalog entry | Real MCP server/provider tests, OAuth refresh and revoke, uninstall-vs-invocation race tests, SSRF and audit consistency |
| Workflow | Visual DAG editing plus execution semantics for branches, parallel joins, loops, approvals, deadlines, retries and recovery | `IN_PROGRESS` across editor/runtime parity | UI/API contract tests, restart recovery, approval resume, loop bounds, parallel joins, compensation and fault injection |
| Token Budget | Atomic reservation, usage settlement, per-tenant/project/user limits, concurrency safety and overage prevention | `CODE_COMPLETE` only for tested paths; production concurrency/provider accounting remains pending | High-concurrency worker tests, provider-reported usage reconciliation, cancellation/failure settlement and over-budget rejection |
| Billing | Subscription plans, entitlement checks, invoices and payment-provider integration | `PLANNED` / `IN_PROGRESS` only where code-backed | Provider sandbox transactions, webhook signature/replay tests, entitlement enforcement, refunds and reconciliation |
| Knowledge / RAG | ACL-aware ingestion/retrieval, embedding compatibility, reindex, deletion and durable object storage | `IN_PROGRESS` for full production lifecycle | Live vector-store tests, tenant ACL tests, object-store integration, deletion/reindex and restart recovery |
| Realtime operations | Chat/Agent/Workflow/deployment event streaming and durable run logs | `IN_PROGRESS` | Reconnect/replay, event ordering, authorization, backpressure and long-running task tests |
| Infrastructure orchestration | Cloud Control → EPH single-node bootstrap → CAPI/Metal3/Ironic → Target control plane → CAPI Pivot → BMH migration → EPH cleanup → Workers | `CODE_COMPLETE` only for individual code-backed phases; end-to-end hardware acceptance remains outstanding | Real EPH and Target clusters, BMC/Redfish/IPA, Ironic provisioning, CAPI Pivot, identity/ownership evidence, cleanup and worker join |
| Networking | Control/data/storage network separation, Multus, OVS/Calico, SR-IOV VF allocation and DPDK dataplane | `IN_PROGRESS` / hardware-lab required | Supported NIC/driver/firmware matrix, VF allocation, MTU, routing, packet/throughput tests and failure recovery |
| Day-2 operations | Upgrade, scale, repair, reclaim, rollback and disaster recovery | `IN_PROGRESS` / acceptance scope to be completed | Repeatable upgrade/rollback and failure-recovery exercises on a representative cluster |
| Production readiness | OIDC, secrets/KMS, mTLS rotation, backup/restore, HA, SLO, alerting, supply-chain signing and load tests | `IN_PROGRESS` | Security review, restore drill, HA/failover tests, SLO evidence, image provenance and capacity tests |
| Documentation governance | README, development plan, architecture inventory and verification matrix share one status vocabulary and evidence links | `IN_PROGRESS` | Every status change links to a commit, test run, integration report or hardware acceptance record |

### Required implementation order

1. Close Project and Chat/Composer behavior, including independent Project and Execution Target selection and the five execution modes.
2. Close the model/security root causes before widening provider or plugin access.
3. Complete Agent Team, Skills, Plugin/MCP and Workflow lifecycle and failure semantics.
4. Prove token-budget enforcement under concurrent workers and real provider usage; then complete subscription billing.
5. Complete the EPH → Target takeover chain with real CAPI/Metal3/Ironic and physical hardware evidence.
6. Complete Day-2 operations, production readiness and evidence-linked release acceptance.

### Infrastructure acceptance boundary

The intended infrastructure lifecycle is:

`Cloud Control` → `EPH Agent (single-node bootstrap)` → `CAPI / CAPM3 / BMO / Ironic` → `Target Control Plane` → `Target Agent` → `CAPI Pivot` → `BMH ownership migration` → `EPH cleanup` → `Worker provisioning` → `NTP / Multi-CNI / SR-IOV / DPDK postflight`.

A phase is not complete merely because a plan, manifest, adapter, dry-run, mock or checkpoint exists. Each side effect must have an idempotent executor, durable record, postflight observation and a failure/retry test. Physical deployment and data-plane claims require a real hardware lab; kind/mock tests are not substitutes.

### Rust-only backend boundary

The SaaS HTTP/API runtime is Rust/Axum. Do not reintroduce Django, FastAPI, Python ASGI, Python ORM migrations, or a Python API fallback. Python may remain only in explicitly scoped Agent/tooling/build/operations code where it is not a second SaaS API runtime. Any old Python API references in historical inventories or migration notes must be labelled historical, not current architecture.

### Evidence and update rules

- Record the exact `main` commit SHA and date for every new status snapshot.
- Link each `TESTED` or `VERIFIED` claim to the specific test, CI run, integration report or hardware evidence.
- Keep external credentials, live provider access and hardware-lab requirements explicit.
- Record blockers and incomplete items; do not silently remove them from the matrix.
- Update README, this plan, architecture inventories and verification matrix together when status semantics or architecture boundaries change.
