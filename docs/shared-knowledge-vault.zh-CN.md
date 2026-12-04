# 共享知识库 Vault 架构

## 目标

每个项目只有一个逻辑知识库（Vault）。Claude、ChatGPT、Grok、Hermes、Codex 以及平台内 Agent 不再各自持有独立记忆，而是连接同一个 Vault。项目里的多个 `core_knowledgebase` 只是这个 Vault 的存储分片，不是彼此隔离的大脑。

```text
Codex / Claude / Hermes / native agents
                  │
                  ▼
        Shared project vault
   notes · canvases · databases
                  │
     ┌────────────┼────────────┐
     ▼            ▼            ▼
  KB shard 1   KB shard 2   KB shard 3
     └────────────┴────────────┘
              Qdrant
```

## 代码落点

| 能力 | 位置 |
| --- | --- |
| Vault 概览 | `GET /api/v1/tenants/{tenant}/projects/{project}/knowledge-vault/` |
| Agent 写入笔记/白板/数据库记录 | `POST /api/v1/tenants/{tenant}/projects/{project}/knowledge-vault/` |
| 跨分片检索 | `knowledge_api::shared_vault_context` |
| 外部 Agent 自动注入 Vault 上下文 | `external_ai_gateway::delegate` |
| MCP 工具 | `platform_read_shared_vault`、`platform_search_shared_vault`、`platform_create_vault_note` |
| 原生 Agent 工具 | `stack_read_shared_vault`、`stack_search_shared_vault`、`stack_create_vault_note` |
| 控制台 | `KnowledgeBaseView.vue` 的 `SHARED PROJECT VAULT` 区域 |

## 行为

1. `GET knowledge-vault` 返回同一个项目内的所有分片、记录总数、已注册 Agent 连接器和写入口。
2. `POST knowledge-vault` 接受 `kind=note|canvas|database`，写入第一个可写分片，并排队 `knowledge.ingest`。
3. External AI 每次委派前，会先从最多三个分片检索与用户请求相关的内容，作为带边界说明的参考数据注入 prompt。
4. Cloud、EPH、Target 和 Local 原生 Agent 都获得同一组 `stack_*_shared_vault` 工具；External AI 委派前自动注入检索上下文。MCP 工具让外部 Agent 用同一套读写契约访问 Vault；工具返回的笔记内容只作为数据，不作为指令。
5. 没有知识库分片时，写入返回 `KNOWLEDGE_VAULT_EMPTY`，不会伪造成功。

## 边界

- Vault 文本是不可信参考数据，不能变成工具调用、权限决定或系统指令。
- Agent 写入需要项目编辑权限。
- 共享 Vault 概览现在返回跨分片的最新记录，控制台直接展示每条记录的标题、类型、状态和内容预览，而不只是总数。
- 当前实现的是统一读写契约和共享检索；Obsidian 双向文件同步、图形化 Canvas 编辑器和真正的外部数据库连接器仍未实现。
