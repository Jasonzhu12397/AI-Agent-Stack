# 发布文档状态说明

本文件原先描述的是早期基于 Python/Django 的 1.1.0 实现，现已不再是
当前产品架构和功能状态的权威说明。

当前 SaaS/API 后端统一使用 Rust。Django 运行时、Django ORM 模型、
管理命令以及 Django 身份迁移兼容代码均不再支持。请勿继续使用旧版
Python API 路径或部署说明。

当前实现应以 `apps/rust-api` 中的 Rust API、`apps/web-studio` 前端、
`apps` 下独立的基础设施 Agent，以及最新架构和部署文档为准。
